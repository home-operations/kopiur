//! The classification table: ONE instance of EVERY leaf failure — the
//! top-level [`MoverError`] variants and every variant of the nested
//! failure-domain enums ([`SpecError`], [`RestoreError`], [`VerifyError`],
//! [`ReplicationError`]) — with the kopia class, retry hint, and failure-block
//! shape each must keep.
//!
//! The nesting is a pure re-grouping: a wrapped error's `Display`, `source()`
//! chain, class, terminality, and persisted [`FailureBlock`] must be exactly
//! what the flat variant produced. [`leaf_name`] is an exhaustive `match` over
//! both levels, so a new variant cannot compile until it is named there, and the
//! [`LEAF_COUNT`] assertion then forces a row for it here.

use super::*;
use crate::batch_delete::HealRefusal;
use crate::status::FailureBlock;

/// How many leaf failures exist across [`MoverError`] and its nested enums.
/// Bump it together with the new row (and the [`leaf_name`] arm).
const LEAF_COUNT: usize = 47;

/// The leaf variant's name, through the nesting. Exhaustive at BOTH levels — no
/// `_ =>` — so it is the compile-time witness that the table names every leaf.
fn leaf_name(e: &MoverError) -> &'static str {
    match e {
        MoverError::Kopia { .. } => "Kopia",
        MoverError::SnapshotIdGone { .. } => "SnapshotIdGone",
        MoverError::BootstrapFailed { .. } => "BootstrapFailed",
        MoverError::Spec(s) => match s {
            SpecError::WorkSpecPathMissing => "WorkSpecPathMissing",
            SpecError::WorkSpecRead { .. } => "WorkSpecRead",
            SpecError::WorkSpecParse { .. } => "WorkSpecParse",
            SpecError::ServerSpecPathMissing => "ServerSpecPathMissing",
            SpecError::ServerSpecRead { .. } => "ServerSpecRead",
            SpecError::ServerSpecParse { .. } => "ServerSpecParse",
        },
        MoverError::CredentialStagingDir { .. } => "CredentialStagingDir",
        MoverError::CredentialWrite { .. } => "CredentialWrite",
        MoverError::ReadyMarkerWrite { .. } => "ReadyMarkerWrite",
        MoverError::Verify(v) => match v {
            VerifyError::VerifyNoSnapshot { .. } => "VerifyNoSnapshot",
            VerifyError::VerifyNoVisibleSnapshot { .. } => "VerifyNoVisibleSnapshot",
            VerifyError::ScratchNotWritable { .. } => "ScratchNotWritable",
            VerifyError::SuccessExprFalse { .. } => "SuccessExprFalse",
            VerifyError::SuccessExprEval { .. } => "SuccessExprEval",
        },
        MoverError::Restore(r) => match r {
            RestoreError::RestoreNoSnapshot { .. } => "RestoreNoSnapshot",
            RestoreError::RestoreNoVisibleSnapshot { .. } => "RestoreNoVisibleSnapshot",
            RestoreError::RestorePathsMissing { .. } => "RestorePathsMissing",
            RestoreError::PartialRestoreInvalid { .. } => "PartialRestoreInvalid",
            RestoreError::RestoreTargetDir { .. } => "RestoreTargetDir",
            RestoreError::RestoreTargetSymlink { .. } => "RestoreTargetSymlink",
            RestoreError::RestoreAsOfInvalid { .. } => "RestoreAsOfInvalid",
        },
        MoverError::StreamPodResolve { .. } => "StreamPodResolve",
        MoverError::StreamExecFailed { .. } => "StreamExecFailed",
        MoverError::KubeClient { .. } => "KubeClient",
        MoverError::StatusPatch { .. } => "StatusPatch",
        MoverError::StatusRead { .. } => "StatusRead",
        MoverError::ResultSerialize { .. } => "ResultSerialize",
        MoverError::ResultConfigMapPatch { .. } => "ResultConfigMapPatch",
        MoverError::ResultConfigMapRead { .. } => "ResultConfigMapRead",
        MoverError::Replication(r) => match r {
            ReplicationError::DestPasswordMissing { .. } => "DestPasswordMissing",
            ReplicationError::MigrateIncomplete { .. } => "MigrateIncomplete",
            ReplicationError::CopyCrSyncIncomplete { .. } => "CopyCrSyncIncomplete",
            ReplicationError::ReplicationCrList { .. } => "ReplicationCrList",
            ReplicationError::PruneIncomplete { .. } => "PruneIncomplete",
        },
        MoverError::Server(s) => match s {
            ServerRunError::OperationNeedsStorage { .. } => "OperationNeedsStorage",
            ServerRunError::SettingNeedsStorage { .. } => "SettingNeedsStorage",
            ServerRunError::ReadOnlyRepository { .. } => "ReadOnlyRepository",
            ServerRunError::CaBundleInvalid(_) => "CaBundleInvalid",
            ServerRunError::CaFileNotInEnvironment { .. } => "CaFileNotInEnvironment",
            ServerRunError::CaFileWrite { .. } => "CaFileWrite",
            ServerRunError::DeletesRefused { .. } => "DeletesRefused",
        },
        MoverError::SeedPasswordMissing { .. } => "SeedPasswordMissing",
        MoverError::Telemetry(_) => "Telemetry",
        MoverError::BatchDeleteIncomplete { .. } => "BatchDeleteIncomplete",
    }
}

fn io() -> std::io::Error {
    std::io::Error::from(std::io::ErrorKind::PermissionDenied)
}

fn json() -> serde_json::Error {
    serde_json::from_str::<serde_json::Value>("{").unwrap_err()
}

fn kube() -> Box<kube::Error> {
    Box::new(kube::Error::LinesCodecMaxLineLengthExceeded)
}

fn kopia(class: KopiaErrorClass) -> KopiaError {
    KopiaError::NonZeroExit {
        args: "snapshot restore".into(),
        code: Some(1),
        class,
        stderr_tail: "boom".into(),
    }
}

/// Every kopia-server leaf with the class kopia's own refusal would have had.
fn server_leaves() -> Vec<(fn() -> ServerRunError, KopiaErrorClass)> {
    vec![
        (
            || ServerRunError::OperationNeedsStorage {
                operation: "Maintenance",
            },
            KopiaErrorClass::UnsupportedOnServer,
        ),
        (
            || ServerRunError::SettingNeedsStorage {
                setting: "throttle",
            },
            KopiaErrorClass::UnsupportedOnServer,
        ),
        (
            || ServerRunError::ReadOnlyRepository {
                operation: "Snapshot",
            },
            KopiaErrorClass::Unknown,
        ),
        (
            || ServerRunError::CaBundleInvalid(CaBundleError::Missing),
            KopiaErrorClass::ServerCertificateUntrusted,
        ),
        (
            || ServerRunError::CaFileNotInEnvironment {
                file: "/x".into(),
                found: None,
            },
            KopiaErrorClass::ServerCertificateUntrusted,
        ),
        (
            || ServerRunError::CaFileWrite {
                file: "/x".into(),
                source: io(),
            },
            KopiaErrorClass::Unknown,
        ),
        (
            || ServerRunError::DeletesRefused {
                refused: 1,
                hidden: 0,
                failed: 0,
                total: 2,
            },
            KopiaErrorClass::ServerAccessDenied,
        ),
    ]
}

/// A person acts on each of these, so each says what to do.
#[test]
fn every_server_refusal_says_how_to_fix_it() {
    for (mk, _) in server_leaves() {
        let message = mk().to_string();
        assert_eq!(kopiur_api::message_shape_issue(&message), None, "{message}");
        assert!(message.contains(" Fix: "), "{message}");
    }
}

fn path() -> PathBuf {
    PathBuf::from("/x")
}

/// Every spec-loading leaf, as constructors (each row is built twice: once
/// bare, once wrapped, to compare the two).
fn spec_leaves() -> Vec<fn() -> SpecError> {
    vec![
        || SpecError::WorkSpecPathMissing,
        || SpecError::WorkSpecRead {
            path: path(),
            source: io(),
        },
        || SpecError::WorkSpecParse {
            path: path(),
            source: json(),
        },
        || SpecError::ServerSpecPathMissing,
        || SpecError::ServerSpecRead {
            path: path(),
            source: io(),
        },
        || SpecError::ServerSpecParse {
            path: path(),
            source: json(),
        },
    ]
}

fn restore_leaves() -> Vec<fn() -> RestoreError> {
    vec![
        || RestoreError::RestoreNoSnapshot {
            identity: "u@h:/p".into(),
        },
        || RestoreError::RestoreNoVisibleSnapshot {
            identity: "u@h:/p".into(),
        },
        || RestoreError::RestorePathsMissing {
            snapshot_id: "k1".into(),
            missing: vec!["a".into()],
        },
        || RestoreError::PartialRestoreInvalid { reason: "no paths" },
        || RestoreError::RestoreTargetDir {
            path: path(),
            source: io(),
        },
        || RestoreError::RestoreTargetSymlink { path: path() },
        || RestoreError::RestoreAsOfInvalid {
            as_of: "yesterday".into(),
            message: "bad".into(),
        },
    ]
}

fn verify_leaves() -> Vec<fn() -> VerifyError> {
    vec![
        || VerifyError::VerifyNoSnapshot {
            source_path: "/p".into(),
        },
        || VerifyError::VerifyNoVisibleSnapshot {
            source_path: "/p".into(),
        },
        || VerifyError::ScratchNotWritable {
            path: path(),
            uid: 65532,
            source: io(),
        },
        || VerifyError::SuccessExprFalse {
            expr: "false".into(),
        },
        || VerifyError::SuccessExprEval {
            source: kopiur_api::ValidationError::Expr(kopiur_api::ExprError::SuccessExprEval {
                expr: "x".into(),
                reason: "undeclared".into(),
            }),
        },
    ]
}

fn replication_leaves() -> Vec<fn() -> ReplicationError> {
    vec![
        || ReplicationError::DestPasswordMissing {
            env_key: crate::env::DEST_KOPIA_PASSWORD,
        },
        || ReplicationError::MigrateIncomplete {
            missing: 1,
            expected: 2,
            sample: "u@h:/p@t".into(),
        },
        || ReplicationError::CopyCrSyncIncomplete {
            failed: 1,
            total: 2,
        },
        || ReplicationError::ReplicationCrList {
            context: "pruning",
            source: kube(),
        },
        || ReplicationError::PruneIncomplete {
            failed: 1,
            total: 2,
        },
    ]
}

/// The top-level (un-nested) leaves with the class each must keep. Only the
/// kopia-backed and bootstrap leaves carry a real class; everything else is the
/// environmental, non-retryable `Unknown`.
fn top_level_leaves() -> Vec<(MoverError, KopiaErrorClass)> {
    use KopiaErrorClass::{AuthFailure, Locked, NotFound, Unknown};
    vec![
        (
            MoverError::Kopia {
                op: KopiaOp::SnapshotRestore,
                source: kopia(Locked),
            },
            Locked,
        ),
        (
            MoverError::SnapshotIdGone {
                op: KopiaOp::SnapshotRestore,
                snapshot_id: "k1".into(),
                why: HealRefusal::NoMatch,
                source: kopia(NotFound),
            },
            NotFound,
        ),
        (
            MoverError::BootstrapFailed {
                class: AuthFailure,
                message: "bad password".into(),
            },
            AuthFailure,
        ),
        (
            MoverError::CredentialStagingDir {
                path: path(),
                source: io(),
            },
            Unknown,
        ),
        (
            MoverError::CredentialWrite {
                env_key: "KOPIA_SFTP_KEY_DATA",
                path: path(),
                source: io(),
            },
            Unknown,
        ),
        (
            MoverError::ReadyMarkerWrite {
                path: path(),
                source: io(),
            },
            Unknown,
        ),
        (
            MoverError::StreamPodResolve {
                detail: "no pod".into(),
            },
            Unknown,
        ),
        (
            MoverError::StreamExecFailed {
                detail: "exec died".into(),
            },
            Unknown,
        ),
        (MoverError::KubeClient { source: kube() }, Unknown),
        (
            MoverError::StatusPatch {
                kind: "Snapshot".into(),
                namespace: "ns".into(),
                name: "n".into(),
                source: kube(),
            },
            Unknown,
        ),
        (
            MoverError::StatusRead {
                kind: "Snapshot".into(),
                namespace: "ns".into(),
                name: "n".into(),
                source: kube(),
            },
            Unknown,
        ),
        (MoverError::ResultSerialize { source: json() }, Unknown),
        (
            MoverError::ResultConfigMapPatch {
                configmap: "cm".into(),
                namespace: "ns".into(),
                source: kube(),
            },
            Unknown,
        ),
        (
            MoverError::ResultConfigMapRead {
                configmap: "cm".into(),
                namespace: "ns".into(),
                source: Box::new(json()),
            },
            Unknown,
        ),
        (
            MoverError::SeedPasswordMissing {
                env_key: crate::env::SEED_KOPIA_PASSWORD,
            },
            Unknown,
        ),
        (
            MoverError::Telemetry(kopiur_telemetry::TelemetryError::UnsupportedProtocol {
                value: "http".into(),
            }),
            Unknown,
        ),
        (
            MoverError::BatchDeleteIncomplete {
                failed: 1,
                total: 2,
            },
            Unknown,
        ),
    ]
}

/// The `Display` + `source()` chain, rendered so two errors compare equal iff
/// they would log / persist identically.
fn chain(e: &dyn std::error::Error) -> Vec<String> {
    let mut out = vec![e.to_string()];
    let mut cur = e.source();
    while let Some(s) = cur {
        out.push(s.to_string());
        cur = s.source();
    }
    out
}

/// A nested leaf must look EXACTLY like the flat variant it replaced: the
/// wrapper's `Display` and `source()` chain are the inner error's own.
fn assert_transparent(inner: &dyn std::error::Error, outer: &MoverError) {
    assert_eq!(
        chain(inner),
        chain(outer),
        "{}: the wrapper changed the message or source chain",
        leaf_name(outer)
    );
}

fn all_leaves() -> Vec<(MoverError, KopiaErrorClass)> {
    let mut rows = top_level_leaves();
    for mk in spec_leaves() {
        assert_transparent(&mk(), &MoverError::from(mk()));
        rows.push((mk().into(), KopiaErrorClass::Unknown));
    }
    for mk in restore_leaves() {
        assert_transparent(&mk(), &MoverError::from(mk()));
        rows.push((mk().into(), KopiaErrorClass::Unknown));
    }
    for mk in verify_leaves() {
        assert_transparent(&mk(), &MoverError::from(mk()));
        rows.push((mk().into(), KopiaErrorClass::Unknown));
    }
    for mk in replication_leaves() {
        assert_transparent(&mk(), &MoverError::from(mk()));
        rows.push((mk().into(), KopiaErrorClass::Unknown));
    }
    for (mk, class) in server_leaves() {
        assert_transparent(&mk(), &MoverError::from(mk()));
        rows.push((mk().into(), class));
    }
    rows
}

#[test]
fn every_leaf_keeps_its_class_terminality_and_failure_block() {
    let rows = all_leaves();
    let names: std::collections::BTreeSet<_> = rows.iter().map(|(e, _)| leaf_name(e)).collect();
    assert_eq!(names.len(), rows.len(), "a leaf is listed twice");
    assert_eq!(
        rows.len(),
        LEAF_COUNT,
        "every leaf failure needs exactly one row: {names:?}"
    );

    for (err, want) in &rows {
        let name = leaf_name(err);
        assert_eq!(err.kopia_class(), *want, "{name}: class drifted");
        assert_eq!(
            err.retry_recommended(),
            want.is_retryable(),
            "{name}: retry hint drifted"
        );

        // The persisted block: class/retry/message straight from the error;
        // only a kopia invocation records an op, exit code, and stderr tail.
        let fb = FailureBlock::from(err);
        assert_eq!(fb.kopia_error_class, want.as_str(), "{name}");
        assert_eq!(fb.retry_recommended, want.is_retryable(), "{name}");
        assert_eq!(fb.message, err.to_string(), "{name}");
        let kopia_backed = matches!(
            err,
            MoverError::Kopia { .. } | MoverError::SnapshotIdGone { .. }
        );
        assert_eq!(fb.op.is_some(), kopia_backed, "{name}: op");
        assert_eq!(fb.exit_code.is_some(), kopia_backed, "{name}: exit code");
        assert_eq!(
            fb.stderr_tail.is_some(),
            kopia_backed,
            "{name}: stderr tail"
        );
    }

    // Spot-pin the one retryable row so the table cannot pass vacuously.
    assert!(rows.iter().any(|(e, _)| e.retry_recommended()));
}

#[test]
fn nested_enums_classify_like_their_wrapper() {
    // Each nested enum's own `kopia_class` must agree with the parent's
    // delegation — callers holding the inner type get the same answer.
    for mk in spec_leaves() {
        assert_eq!(mk().kopia_class(), MoverError::from(mk()).kopia_class());
    }
    for mk in restore_leaves() {
        assert_eq!(mk().kopia_class(), MoverError::from(mk()).kopia_class());
    }
    for mk in verify_leaves() {
        assert_eq!(mk().kopia_class(), MoverError::from(mk()).kopia_class());
    }
    for mk in replication_leaves() {
        assert_eq!(mk().kopia_class(), MoverError::from(mk()).kopia_class());
    }
}
