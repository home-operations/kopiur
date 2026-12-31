use super::*;

#[test]
fn kopia_op_labels_are_stable_for_every_variant() {
    // Loop over every op: the label must be non-empty, lowercase-stable,
    // and distinct (these strings are greppable log/message anchors).
    let all = [
        KopiaOp::RepositoryConnect,
        KopiaOp::ThrottleSet,
        KopiaOp::PolicySet,
        KopiaOp::PolicyReplace,
        KopiaOp::SnapshotCreate,
        KopiaOp::SnapshotRestore,
        KopiaOp::SnapshotDelete,
        KopiaOp::SnapshotPin,
        KopiaOp::BatchDeleteSnapshotList,
        KopiaOp::MaintenanceConnect,
        KopiaOp::MaintenanceSetClient,
        KopiaOp::MaintenanceInfo,
        KopiaOp::MaintenanceSetOwner,
        KopiaOp::MaintenanceRun,
        KopiaOp::VerifyConnect,
        KopiaOp::SnapshotVerify,
        KopiaOp::QuickVerifySnapshotList,
        KopiaOp::RestoreSnapshotList,
        KopiaOp::RestorePathProbe,
        KopiaOp::DeepVerifySnapshotList,
        KopiaOp::DeepVerifyRestore,
        KopiaOp::ReplicateConnect,
        KopiaOp::RepositorySyncTo,
        KopiaOp::BrowseConnect,
        KopiaOp::SnapshotReplicateSourceConnect,
        KopiaOp::SnapshotReplicateDestConnect,
        KopiaOp::SourcePasswordProbe,
        KopiaOp::SnapshotMigrate,
        KopiaOp::SourceSnapshotList,
        KopiaOp::DestSnapshotList,
        KopiaOp::SourcePolicyExport,
        KopiaOp::DestPolicyList,
        KopiaOp::DestPolicyImport,
        KopiaOp::DestRetentionPin,
        KopiaOp::SeedSourceConnect,
        KopiaOp::SeedLocalConnect,
        KopiaOp::SeedSourcePasswordProbe,
        KopiaOp::SeedSourceSnapshotList,
        KopiaOp::SeedLocalSnapshotList,
        KopiaOp::SeedSyncTo,
        KopiaOp::SeedMigrate,
        KopiaOp::SeedLocalCreate,
    ];
    let mut seen = std::collections::BTreeSet::new();
    for op in all {
        let label = op.as_str();
        assert!(!label.is_empty());
        assert!(seen.insert(label), "duplicate op label {label}");
    }
    // Pin the EXACT connect label: it is persisted into
    // `status.failure.op` and the controller's repository-shaped nudge
    // gate compares against it (#345) — silent drift would also orphan the
    // op values already written into existing CR statuses.
    assert_eq!(KopiaOp::RepositoryConnect.as_str(), "repository connect");
}

#[test]
fn kopia_class_delegates_to_the_source_class() {
    // A retryable kopia failure (locked repo) stays retryable through the
    // mover wrapper; an auth failure stays terminal.
    let locked = MoverError::Kopia {
        op: KopiaOp::MaintenanceRun,
        source: KopiaError::NonZeroExit {
            args: "maintenance run".into(),
            code: Some(1),
            class: KopiaErrorClass::Locked,
            stderr_tail: "repository is locked".into(),
        },
    };
    assert_eq!(locked.kopia_class(), KopiaErrorClass::Locked);
    assert!(locked.retry_recommended());

    let auth = MoverError::BootstrapFailed {
        class: KopiaErrorClass::AuthFailure,
        message: "invalid repository password".into(),
    };
    assert_eq!(auth.kopia_class(), KopiaErrorClass::AuthFailure);
    assert!(!auth.retry_recommended());
}

#[test]
fn environmental_failures_classify_unknown_and_non_retryable() {
    // Config/environment problems don't fix themselves on a blind re-run.
    let parse = MoverError::from(SpecError::WorkSpecParse {
        path: PathBuf::from("/spec/work.json"),
        source: serde_json::from_str::<serde_json::Value>("{").unwrap_err(),
    });
    assert_eq!(parse.kopia_class(), KopiaErrorClass::Unknown);
    assert!(!parse.retry_recommended());

    let cred = MoverError::CredentialWrite {
        env_key: "KOPIA_SFTP_KEY_DATA",
        path: PathBuf::from("/kopia-cache/creds/sftp_key"),
        source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
    };
    assert_eq!(cred.kopia_class(), KopiaErrorClass::Unknown);
}

// --- message texts a human acts on (the what/why/fix rule) ---

#[test]
fn kopia_message_preserves_the_historical_op_failed_shape() {
    let err = MoverError::Kopia {
        op: KopiaOp::MaintenanceConnect,
        source: KopiaError::NonZeroExit {
            args: "repository connect".into(),
            code: Some(1),
            class: KopiaErrorClass::RepositoryUnavailable,
            stderr_tail: "dial tcp: connection refused".into(),
        },
    };
    let msg = err.to_string();
    assert!(
        msg.starts_with("maintenance connect failed (class RepositoryUnavailable):"),
        "{msg}"
    );
    assert!(msg.contains("connection refused"), "{msg}");
}

#[test]
fn bootstrap_failed_message_is_byte_identical_to_the_historical_string() {
    // The controller and e2e logs grep for this exact shape; it must not
    // drift when the anyhow! call became a typed variant.
    let err = MoverError::BootstrapFailed {
        class: KopiaErrorClass::AccessDenied,
        message: "Access Denied".into(),
    };
    assert_eq!(
        err.to_string(),
        "repository bootstrap failed (class AccessDenied): Access Denied"
    );
}

#[test]
fn work_spec_messages_name_the_env_var_and_path() {
    assert!(
        MoverError::from(SpecError::WorkSpecPathMissing)
            .to_string()
            .contains("KOPIUR_WORK_SPEC_PATH")
    );
    let read = MoverError::from(SpecError::WorkSpecRead {
        path: PathBuf::from("/spec/work.json"),
        source: std::io::Error::from(std::io::ErrorKind::NotFound),
    });
    let msg = read.to_string();
    assert!(msg.contains("/spec/work.json"), "{msg}");
    // The fix points at the inline-env contract (the controller no longer
    // mounts a work-spec ConfigMap).
    assert!(msg.contains("KOPIUR_WORK_SPEC"), "{msg}");
}

#[test]
fn credential_write_names_the_env_key_and_the_fix() {
    let err = MoverError::CredentialWrite {
        env_key: "KOPIA_GCS_CREDENTIALS",
        path: PathBuf::from("/kopia-cache/creds/gcs-credentials.json"),
        source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
    };
    let msg = err.to_string();
    assert!(msg.contains("$KOPIA_GCS_CREDENTIALS"), "{msg}");
    assert!(msg.contains("credentials Secret"), "{msg}");
    assert!(msg.contains("emptyDir is writable"), "{msg}");
}

#[test]
fn ready_marker_write_names_the_path_and_the_fix() {
    let err = MoverError::ReadyMarkerWrite {
        path: PathBuf::from(crate::env::READY_MARKER),
        source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
    };
    let msg = err.to_string();
    assert!(
        msg.contains("/var/cache/kopia/.kopiur-session-ready"),
        "{msg}"
    );
    assert!(msg.contains("writable by the mover's UID"), "{msg}");
    assert_eq!(err.kopia_class(), KopiaErrorClass::Unknown);
}

#[test]
fn scratch_not_writable_names_the_path_uid_and_fix_and_is_non_retryable() {
    let err = MoverError::from(VerifyError::ScratchNotWritable {
        path: PathBuf::from("/scratch"),
        uid: 65532,
        source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
    });
    let msg = err.to_string();
    // what: the path and the running uid
    assert!(msg.contains("/scratch"), "{msg}");
    assert!(msg.contains("uid 65532"), "{msg}");
    // fix: the actionable knobs the user/operator sets
    assert!(msg.contains("verification.deep.capacity"), "{msg}");
    assert!(msg.contains("emptyDir"), "{msg}");
    // an environmental/config problem: a blind re-run won't help
    assert_eq!(err.kopia_class(), KopiaErrorClass::Unknown);
    assert!(!err.retry_recommended());
}

#[test]
fn verify_no_snapshot_message_is_what_why_fix_without_the_nonexistent_field() {
    let err = MoverError::from(VerifyError::VerifyNoSnapshot {
        source_path: "/pvc/agregarr".into(),
    });
    let msg = err.to_string();
    // what: no snapshot found for the source path
    assert!(msg.contains("/pvc/agregarr"), "{msg}");
    assert!(msg.contains("verification found no snapshot"), "{msg}");
    // why: the repository has no snapshot for this identity yet
    assert!(msg.contains("no snapshot for this identity yet"), "{msg}");
    // fix: run a backup first
    assert!(msg.contains("Run a backup first"), "{msg}");
    // must NOT recommend the nonexistent CRD field
    assert!(
        !msg.contains("snapshotID") && !msg.contains("snapshotId"),
        "message must not reference the nonexistent verify.deep.snapshotID field: {msg}"
    );
}

#[test]
fn success_expr_messages_match_the_historical_patch_bodies() {
    let f = MoverError::from(VerifyError::SuccessExprFalse {
        expr: "stats.files > 0".into(),
    });
    assert_eq!(
        f.to_string(),
        "verification successExpr evaluated false: \"stats.files > 0\""
    );
}

#[test]
fn batch_delete_incomplete_names_the_counts_and_is_idempotent_retry_friendly() {
    let err = MoverError::BatchDeleteIncomplete {
        failed: 2,
        total: 5,
    };
    let msg = err.to_string();
    // what: how many of the batch failed
    assert!(msg.contains("2 of 5 member deletes failed"), "{msg}");
    // fix: a retry only re-attempts what is outstanding
    assert!(msg.contains("still outstanding"), "{msg}");
    assert_eq!(err.kopia_class(), KopiaErrorClass::Unknown);
}

#[test]
fn seed_password_missing_names_the_env_var_and_the_projection_prerequisite() {
    let err = MoverError::SeedPasswordMissing {
        env_key: crate::env::SEED_KOPIA_PASSWORD,
    };
    let msg = err.to_string();
    // what: the exact env var, so it is greppable in the Job spec
    assert!(msg.contains("$KOPIUR_SEED_KOPIA_PASSWORD"), "{msg}");
    // why: it belongs to the SOURCE repository, not this one
    assert!(
        msg.contains("source repository exists and its encryption Secret"),
        "{msg}"
    );
    // fix: the cross-namespace case needs projection AND the install flag
    assert!(msg.contains("spec.seed.credentialProjection"), "{msg}");
    assert!(msg.contains("features.credentialProjection"), "{msg}");
    // Environmental/config: re-running the same pod will not help.
    assert_eq!(err.kopia_class(), KopiaErrorClass::Unknown);
    assert!(!err.retry_recommended());
    // Authored through a bash heredoc, not a Python one (the wrapped-
    // whitespace defect that hit the C1 literals).
    assert!(!msg.contains("   "), "wrapped source whitespace: {msg}");
}

#[test]
fn dest_password_missing_names_the_env_var_and_the_fix() {
    let err = MoverError::from(ReplicationError::DestPasswordMissing {
        env_key: crate::env::DEST_KOPIA_PASSWORD,
    });
    let msg = err.to_string();
    // what: the exact env var
    assert!(msg.contains("$KOPIUR_DEST_KOPIA_PASSWORD"), "{msg}");
    // fix: where the value comes from
    assert!(msg.contains("encryption Secret"), "{msg}");
    assert_eq!(err.kopia_class(), KopiaErrorClass::Unknown);
    assert!(!err.retry_recommended());
}

#[test]
fn migrate_incomplete_names_counts_sample_and_the_exit_zero_caveat() {
    let err = MoverError::from(ReplicationError::MigrateIncomplete {
        missing: 3,
        expected: 12,
        sample: "a@h:/p@2026-08-01T00:00:00Z, b@h:/q@2026-08-02T00:00:00Z".into(),
        reported: migrate_problems(&kopiur_kopia::MigrateReport {
            problems: [
                "Error when processing \"f\": BLOB not found".into(),
                "unable to migrate source: BLOB not found".into(),
            ]
            .into(),
        }),
    });
    let msg = err.to_string();
    assert!(msg.contains("3 of 12"), "{msg}");
    // why: the source kopia gave up on is quoted, not just one of its files.
    assert!(msg.contains("2 problem(s)"), "{msg}");
    assert!(
        msg.contains("unable to migrate source: BLOB not found"),
        "{msg}"
    );
    assert!(msg.contains("pod logs"), "{msg}");
    // sample list is present, plus the retry guidance.
    assert!(msg.contains("a@h:/p@2026-08-01T00:00:00Z"), "{msg}");
    assert!(msg.contains("Retried automatically"), "{msg}");
    assert_eq!(err.kopia_class(), KopiaErrorClass::Unknown);
}

/// Nothing reported: the message must not send anyone to look for an error that
/// is not in the log (#934).
#[test]
fn migrate_problems_says_when_kopia_reported_nothing() {
    let msg = migrate_problems(&kopiur_kopia::MigrateReport::default());
    assert!(msg.contains("reported no error"), "{msg}");
    assert!(!msg.contains("logs"), "{msg}");
}

/// A long kopia line is cut, on a character boundary, so status stays readable.
#[test]
fn migrate_problems_cuts_a_long_line() {
    let msg = migrate_problems(&kopiur_kopia::MigrateReport {
        problems: ["é".repeat(5000)].into(),
    });
    assert!(msg.len() < 500, "{} bytes", msg.len());
    assert!(msg.ends_with('…'), "{msg}");
}

#[test]
fn copy_cr_and_prune_incompletes_name_counts_and_convergence() {
    let sync = MoverError::from(ReplicationError::CopyCrSyncIncomplete {
        failed: 2,
        total: 40,
    });
    let msg = sync.to_string();
    assert!(msg.contains("2 of 40"), "{msg}");
    assert!(msg.contains("next run retries"), "{msg}");

    let prune = MoverError::from(ReplicationError::PruneIncomplete {
        failed: 1,
        total: 5,
    });
    let msg = prune.to_string();
    assert!(msg.contains("1 of 5"), "{msg}");
    assert!(msg.contains("next run retries"), "{msg}");
}

#[test]
fn source_chain_is_preserved() {
    let err = MoverError::Kopia {
        op: KopiaOp::SnapshotCreate,
        source: KopiaError::EmptyOutput {
            context: "snapshot create".into(),
            stderr_tail: String::new(),
        },
    };
    assert!(
        std::error::Error::source(&err).is_some(),
        "the KopiaError source must stay inspectable"
    );
}

/// Both stdin-producer failures are TERMINAL through the mover wrapper
/// (#451): the repository was never at fault, an identical attempt reproduces
/// the same failure, and each attempt re-execs the user's command against
/// their live database.
///
/// SCOPE: "terminal" here means `retry_recommended() == false`, which is what
/// rides on `status.failure.retryRecommended` and what the OPERATOR reasons
/// about. It does NOT stop the Kubernetes Job retrying — the mover exits
/// non-zero and the Job's `backoffLimit` (default 2) may schedule replacement
/// pods; nothing reads `retryRecommended` today. Stopping the kubelet needs
/// the Job deleted, as the controller's wedged-pod path does.
#[test]
fn stdin_producer_failures_are_terminal() {
    for source in [
        KopiaError::StdinProducerFailed {
            detail: "the producer exited 2".into(),
            stderr_tail: String::new(),
        },
        KopiaError::StdinProducerWroteNothing {
            args: "snapshot create /stream/dump.sql --stdin-file dump.sql".into(),
            stderr_tail: String::new(),
        },
    ] {
        let err = MoverError::Kopia {
            op: KopiaOp::SnapshotCreate,
            source,
        };
        assert_eq!(err.kopia_class(), KopiaErrorClass::Unknown);
        assert!(
            !err.retry_recommended(),
            "a failed stdin producer must never be retried: {err}"
        );
    }
}

mod classification_table;
