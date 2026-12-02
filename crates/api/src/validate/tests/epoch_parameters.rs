use super::*;

#[test]
fn epoch_parameters_are_optional_and_accept_go_durations() {
    // The inert case: no parameters block at all changes nothing.
    assert!(validate_repository(&repo_yaml(REPO_BASE)).is_empty());
    // The reporter's fix.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 6h\n    refreshFrequency: 20m\n    \
         advanceOnCount: 20\n    advanceOnSizeMiB: 10\n    checkpointFrequency: 7\n    \
         deleteParallelism: 4\n"
    ));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn an_unparseable_epoch_duration_is_rejected_at_admission() {
    // These are the first CRD durations that reach a kopia CLI, so the webhook's promise —
    // a value it admits never fails at reconcile time — has teeth here.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: every-6-hours\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty());
    assert!(msg.contains("minDuration"), "{msg}");
    assert!(
        msg.contains("6h") || msg.contains("Go-style"),
        "must show the grammar: {msg}"
    );
}

#[test]
fn an_epoch_duration_beyond_kopias_range_is_rejected() {
    // parse_go_duration accepts a bare seconds count of any size, but kopia stores these
    // as a Go time.Duration — an i64 NANOSECOND count, max ~292 years. Left unbounded,
    // `as_nanos() as i64` in the drift comparator wraps to a NEGATIVE number
    // (999999999999999999s -> -6930898828444486144), which would report drift against
    // every observation and re-apply set-parameters on every bootstrap forever.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: \"999999999999999999\"\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(
        !errs.is_empty(),
        "a duration beyond i64 nanoseconds must be rejected"
    );
    assert!(
        msg.contains("292 years") || msg.contains("too large"),
        "{msg}"
    );

    // The realistic values stay valid — the bound must not tax anyone.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}parameters:\n  epoch:\n    minDuration: 6h\n    refreshFrequency: 20m\n"
    ));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn non_positive_epoch_counts_are_rejected() {
    for field in [
        "advanceOnCount",
        "advanceOnSizeMiB",
        "checkpointFrequency",
        "deleteParallelism",
    ] {
        let spec = repo_yaml(&format!(
            "{REPO_BASE}parameters:\n  epoch:\n    {field}: 0\n"
        ));
        let errs = validate_repository(&spec);
        assert!(!errs.is_empty(), "{field}: 0 must be rejected");
        assert!(format!("{errs:?}").contains(field));
    }
}

#[test]
fn a_read_only_repository_cannot_declare_epoch_parameters() {
    // `kopia repository set-parameters` rewrites the repository-global format blob and
    // HARD-ERRORS on a read-only connection (`storage is read-only`). Silently ignoring
    // the block would leave the user watching a setting that can never land; reject it,
    // the way an NFS source + volumeSnapshotClassName is rejected.
    let spec = repo_yaml(&format!(
        "{REPO_BASE}mode: ReadOnly\nparameters:\n  epoch:\n    minDuration: 6h\n"
    ));
    let errs = validate_repository(&spec);
    let msg = format!("{errs:?}");
    assert!(!errs.is_empty(), "ReadOnly + parameters must be rejected");
    assert!(msg.contains("ReadOnly"), "{msg}");
    assert!(msg.contains("mode: ReadWrite"), "must name the fix: {msg}");

    // ReadOnly WITHOUT parameters stays valid — this must not tax a plain consumer repo.
    let spec = repo_yaml(&format!("{REPO_BASE}mode: ReadOnly\n"));
    assert!(validate_repository(&spec).is_empty());
}

#[test]
fn cluster_repository_gets_the_identical_parameters_rules() {
    // The two kinds have fully duplicated reconcilers, so a rule that lands on only one of
    // them is the classic way half this API surface ships as a silent no-op.
    let base = "backend: { filesystem: { path: /repo } }\n\
                encryption: { passwordSecretRef: { name: s, namespace: kopiur-system, key: KOPIA_PASSWORD } }\n\
                allowedNamespaces: { all: true }\n";
    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}parameters:\n  epoch:\n    minDuration: nonsense\n"
    ));
    let errs = validate_cluster_repository(&spec);
    assert!(
        format!("{errs:?}").contains("minDuration"),
        "ClusterRepository must validate spec.parameters too: {errs:?}"
    );

    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}mode: ReadOnly\nparameters:\n  epoch:\n    minDuration: 6h\n"
    ));
    assert!(
        !validate_cluster_repository(&spec).is_empty(),
        "a ReadOnly ClusterRepository must reject parameters as well"
    );

    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
        "{base}parameters:\n  epoch:\n    minDuration: 6h\n"
    ));
    assert!(validate_cluster_repository(&spec).is_empty());
}
