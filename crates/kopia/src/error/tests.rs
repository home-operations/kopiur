use super::*;

mod server;

#[test]
fn classify_known_patterns() {
    assert_eq!(
        KopiaErrorClass::classify("ERROR error connecting to repository: dial tcp ..."),
        KopiaErrorClass::RepositoryUnavailable
    );
    assert_eq!(
        KopiaErrorClass::classify("invalid repository password"),
        KopiaErrorClass::AuthFailure
    );
    assert_eq!(
        KopiaErrorClass::classify("lstat /nope: no such file or directory"),
        KopiaErrorClass::NotFound
    );
    assert_eq!(
        KopiaErrorClass::classify("repository is locked by another process"),
        KopiaErrorClass::Locked
    );
    assert_eq!(
        KopiaErrorClass::classify("upload error: unsupported source"),
        KopiaErrorClass::SourceError
    );
    assert_eq!(
        KopiaErrorClass::classify("something totally unexpected"),
        KopiaErrorClass::Unknown
    );
}

/// The populator-fanout flake, verbatim from CI (trimmed): a write through a
/// read-only repository mount, wrapped in Go stack frames named
/// `…Locked`. It was classified `Locked` — retryable — off those frame
/// names. A read-only mount is a permanent, not-writable condition.
#[test]
fn classify_a_read_only_file_system_as_permission_denied_not_locked() {
    let ci = "unable to find snapshot manifests: error auto-compacting contents: unable to \
             flush contents after auto-compaction: error writing pack file: unable to complete \
             PutBlobInPath:/repo/q8a/6fd/fb456db61e1acaaac11353cefa9-sdd0e288b11614b14147.f \
             despite 2 retries: cannot create temporary file: cannot create directory: \
             unexpected error creating directory: mkdir /repo/q8a: read-only file system\n\
             github.com/kopia/kopia/repo/manifest.(*committedManifestManager).maybeCompactLocked\n\
             github.com/kopia/kopia/repo/manifest.(*committedManifestManager).loadCommittedContentsLocked";
    assert_eq!(
        KopiaErrorClass::classify(ci),
        KopiaErrorClass::PermissionDenied
    );
    assert!(!KopiaErrorClass::classify(ci).is_retryable());
}

/// Issue #477, verbatim: a remote backend dropping connections while the
/// index loads. The repository failed to OPEN, a transient backend fault,
/// so it must be retryable. As `Unknown` the batch-delete fallback would
/// re-open the same struggling repository once per member.
#[test]
fn classify_index_load_failures_as_repository_unavailable() {
    let issue_477 = "failed to open repository: unable to create shared content manager: \
             error loading indexes: error downloading indexes: error loading index blob \
             xn45_abc: getContent: unable to complete GetBlob(xn45_abc,0,-1) despite 10 \
             retries: unexpected EOF";
    assert_eq!(
        KopiaErrorClass::classify(issue_477),
        KopiaErrorClass::RepositoryUnavailable
    );
    assert_eq!(
        KopiaErrorClass::classify("error reading blob: unexpected EOF"),
        KopiaErrorClass::RepositoryUnavailable
    );
    // The earlier arms still win on a failed open with a specific cause.
    assert_eq!(
        KopiaErrorClass::classify("failed to open repository: invalid repository password"),
        KopiaErrorClass::AuthFailure
    );
    assert_eq!(
        KopiaErrorClass::classify("failed to open repository: repository not initialized"),
        KopiaErrorClass::NotFound
    );
}

/// Issue #830, verbatim (bucket and endpoint redacted): an S3 backend closing
/// the connection during `kopia repository connect`. A transient backend
/// fault, so it must be retryable. As `Unknown` the re-verify of a
/// once-`Ready` repository parked it at terminal `Failed`, and every backup
/// behind it stalled until a spec edit.
#[test]
fn classify_connect_path_connection_drops_as_repository_unavailable() {
    let issue_830 = "can't connect to storage: error retrieving storage config from bucket \
             \"bucket\": Get \"https://s3.example.com:9000/bucket/?location=\": Connection \
             closed by foreign host https://s3.example.com:9000/bucket/?location=. Retry again.";
    assert_eq!(
        KopiaErrorClass::classify(issue_830),
        KopiaErrorClass::RepositoryUnavailable
    );
    assert!(KopiaErrorClass::classify(issue_830).is_retryable());
    for dropped in [
        "can't connect to storage: error retrieving storage config from bucket \"bucket\": EOF",
        "read tcp 10.0.0.1:41234->10.0.0.2:9000: read: connection reset by peer",
        "write tcp 10.0.0.1:41234->10.0.0.2:9000: write: broken pipe",
    ] {
        assert_eq!(
            KopiaErrorClass::classify(dropped),
            KopiaErrorClass::RepositoryUnavailable,
            "{dropped}"
        );
    }
    // The earlier arms still win on a connect failure with a specific cause.
    assert_eq!(
        KopiaErrorClass::classify(
            "can't connect to storage: error retrieving storage config from bucket \
                 \"bucket\": Access Denied"
        ),
        KopiaErrorClass::AccessDenied
    );
    assert_eq!(
        KopiaErrorClass::classify(
            "can't connect to storage: invalid repository password: connection closed"
        ),
        KopiaErrorClass::AuthFailure
    );
    assert_eq!(
        KopiaErrorClass::classify(
            "can't connect to storage: unable to open /repo: no such file or directory"
        ),
        KopiaErrorClass::NotFound
    );
}

#[test]
fn classify_dns_and_tls_failures_as_repository_unavailable() {
    // DNS resolution failure (Go's net resolver phrasing): the backend
    // hostname doesn't resolve — the backend is unreachable, the gate
    // should engage (#345).
    assert_eq!(
        KopiaErrorClass::classify(
            "unable to open repository: lookup minio.storage.svc on 10.96.0.10:53: \
                 no such host"
        ),
        KopiaErrorClass::RepositoryUnavailable
    );
    assert_eq!(
        KopiaErrorClass::classify("dial tcp: lookup s3.example.com: no such host"),
        KopiaErrorClass::RepositoryUnavailable
    );
    // TLS handshake / certificate trust failures: unreachable-as-configured.
    assert_eq!(
        KopiaErrorClass::classify("tls: failed to verify certificate"),
        KopiaErrorClass::RepositoryUnavailable
    );
    assert_eq!(
        KopiaErrorClass::classify("x509: certificate signed by unknown authority"),
        KopiaErrorClass::RepositoryUnavailable
    );
    assert_eq!(
        KopiaErrorClass::classify("certificate has expired or is not yet valid"),
        KopiaErrorClass::RepositoryUnavailable
    );
    // All of these are transient/config-external → retryable.
    assert!(KopiaErrorClass::RepositoryUnavailable.is_retryable());
}

#[test]
fn widened_arms_do_not_shadow_existing_classifications() {
    // The new DNS/TLS substrings sit in the RepositoryUnavailable arm,
    // AFTER every more-specific arm — existing classifications must be
    // byte-for-byte unchanged.
    assert_eq!(
        KopiaErrorClass::classify("invalid repository password"),
        KopiaErrorClass::AuthFailure
    );
    assert_eq!(
        KopiaErrorClass::classify("access denied"),
        KopiaErrorClass::AccessDenied
    );
    assert_eq!(
        KopiaErrorClass::classify("no such file or directory"),
        KopiaErrorClass::NotFound
    );
    // A certificate-flavored message that ALSO carries an auth/authz
    // phrasing still classifies by the earlier, more specific arm.
    assert_eq!(
        KopiaErrorClass::classify("certificate auth: access denied"),
        KopiaErrorClass::AccessDenied
    );
    // "not initialized" (empty backend) keeps winning over the connect
    // prefix — the ordering the NotFound arm's comment documents.
    assert_eq!(
        KopiaErrorClass::classify(
            "error connecting to repository: repository not initialized in the \
                 provided storage"
        ),
        KopiaErrorClass::NotFound
    );
}

#[test]
fn classify_uninitialized_repository_as_not_found() {
    // Regression: connecting to an empty backend (no kopia repo at the prefix)
    // makes kopia emit `repo.ErrRepositoryNotInitialized`, which the CLI wraps
    // with its generic connect prefix. That prefix matches the
    // RepositoryUnavailable arm, so without an explicit "not initialized" check
    // the empty-bucket case was misclassified as a transient unreachable backend
    // — and the mover's `not_initialized()` path (keyed on NotFound) never fired,
    // so the operator saw "backend unreachable; retry" instead of the actionable
    // "set spec.create.enabled: true". It must classify as NotFound.
    assert_eq!(
        KopiaErrorClass::classify(
            "ERROR error connecting to repository: repository not initialized in the \
                 provided storage"
        ),
        KopiaErrorClass::NotFound
    );
    // Bare form (no connect prefix) classifies the same way.
    assert_eq!(
        KopiaErrorClass::classify("repository not initialized in the provided storage"),
        KopiaErrorClass::NotFound
    );
    // NotFound is non-retryable: the fix is a spec change, not a blind retry.
    assert!(!KopiaErrorClass::NotFound.is_retryable());
}

#[test]
fn notfound_distinguishes_uninitialized_from_missing_path() {
    // A genuinely empty backend (format blob absent) → uninitialized: the health
    // probe may treat this as a candidate "vanished" repository.
    assert!(notfound_is_uninitialized(
        "ERROR error connecting to repository: repository not initialized in the \
             provided storage"
    ));
    // A missing path / unbound mount also classifies NotFound, but is a backend/
    // mount fault — NOT an empty repository. Must NOT read as uninitialized, so the
    // probe never misreads a mis-mounted volume as a wipe (and never nudges a recreate).
    assert!(!notfound_is_uninitialized(
        "open /repo/kopia.repository: no such file or directory"
    ));
    assert!(!notfound_is_uninitialized("stat /mnt/nas: does not exist"));
    // Both still classify as NotFound (so first-bootstrap `create` fires for either).
    assert_eq!(
        KopiaErrorClass::classify("open /repo/kopia.repository: no such file or directory"),
        KopiaErrorClass::NotFound
    );
}

#[test]
fn classify_access_denied_and_permission_denied() {
    // The exact RustFS/S3 message we observed live (bucket missing, masked as
    // Access Denied) must classify as AccessDenied, not Unknown.
    assert_eq!(
        KopiaErrorClass::classify(
            "can't connect to storage: error retrieving storage config from bucket \
                 \"kopiur\": Access Denied"
        ),
        KopiaErrorClass::AccessDenied
    );
    assert_eq!(
        KopiaErrorClass::classify("403 Forbidden"),
        KopiaErrorClass::AccessDenied
    );
    // Filesystem repo path not writable by our UID → PermissionDenied, NOT
    // the old SourceError (which marked it retryable).
    assert_eq!(
        KopiaErrorClass::classify("unable to create directory /repo: permission denied"),
        KopiaErrorClass::PermissionDenied
    );
    assert_eq!(
        KopiaErrorClass::classify("open /repo/kopia.repository: operation not permitted"),
        KopiaErrorClass::PermissionDenied
    );
}

#[test]
fn from_label_roundtrips_every_variant() {
    for c in KopiaErrorClass::ALL {
        assert_eq!(KopiaErrorClass::from_label(c.as_str()), c);
    }
    assert_eq!(
        KopiaErrorClass::from_label("not-a-real-class"),
        KopiaErrorClass::Unknown
    );
}

#[test]
fn summary_is_stable_and_volatile_free() {
    // Every class yields a non-empty, stable summary with no per-attempt
    // volatile content (the temp-filename suffix kopia emits in stderr must
    // never leak into the condition message — that volatility is what caused
    // the reconcile hot-loop).
    for c in KopiaErrorClass::ALL {
        let s = c.summary();
        assert!(!s.is_empty());
        assert!(
            !s.contains(".shards"),
            "summary leaks a volatile temp path: {s}"
        );
        assert!(
            !s.contains(".tmp"),
            "summary leaks a volatile temp path: {s}"
        );
        // Stable across calls (it returns a 'static str, but assert intent).
        assert_eq!(s, c.summary());
    }
    // The PermissionDenied summary is the actionable one for the reported bug.
    assert!(
        KopiaErrorClass::PermissionDenied
            .summary()
            .contains("not writable")
    );
}

#[test]
fn retryable_classification() {
    assert!(KopiaErrorClass::RepositoryUnavailable.is_retryable());
    assert!(KopiaErrorClass::Locked.is_retryable());
    assert!(!KopiaErrorClass::AuthFailure.is_retryable());
    assert!(!KopiaErrorClass::AccessDenied.is_retryable());
    assert!(!KopiaErrorClass::PermissionDenied.is_retryable());
    assert!(!KopiaErrorClass::NotFound.is_retryable());
    assert!(!KopiaErrorClass::Unknown.is_retryable());
    assert!(!KopiaErrorClass::ServerAccessDenied.is_retryable());
    assert!(!KopiaErrorClass::ServerCertificateUntrusted.is_retryable());
    assert!(!KopiaErrorClass::UnsupportedOnServer.is_retryable());
}

#[test]
fn tail_keeps_last_lines() {
    let blob: String = (0..50)
        .map(|i| format!("line {i}\n"))
        .collect::<Vec<_>>()
        .join("");
    let tail = tail_lines(&blob);
    let kept: Vec<&str> = tail.lines().collect();
    assert_eq!(kept.len(), STDERR_TAIL_LINES);
    assert_eq!(*kept.last().unwrap(), "line 49");
}

#[test]
fn error_class_propagation() {
    let e = KopiaError::NonZeroExit {
        args: "snapshot create".into(),
        code: Some(1),
        class: KopiaErrorClass::Locked,
        stderr_tail: "repository is locked".into(),
    };
    assert_eq!(e.class(), KopiaErrorClass::Locked);
    assert_eq!(e.stderr_tail(), Some("repository is locked"));
}

/// The labels are metric label values and are stored in status, so renaming one breaks
/// dashboards and makes a persisted failure read as `Unknown`.
#[test]
fn class_labels_are_stable() {
    assert_eq!(
        KopiaErrorClass::ALL.map(|c| c.as_str()),
        [
            "RepositoryUnavailable",
            "AuthFailure",
            "AccessDenied",
            "PermissionDenied",
            "NotFound",
            "Locked",
            "SourceError",
            "ServerAccessDenied",
            "ServerCertificateUntrusted",
            "UnsupportedOnServer",
            "Unknown",
        ]
    );
}
