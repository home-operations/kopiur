//! Browse data plane: every variant says what failed, why, and the fix.

use super::*;

#[test]
fn snapshot_not_browsable_names_the_status_field_and_fix() {
    let msg = OpsError::SnapshotNotBrowsable {
        name: "db-1".into(),
        reason: "phase is Running".into(),
    }
    .to_string();
    assert!(msg.contains("Snapshot \"db-1\" cannot be browsed"), "{msg}");
    assert!(msg.contains("phase is Running"), "{msg}");
    assert!(msg.contains("status.snapshot.kopiaSnapshotID"), "{msg}");
    assert!(msg.contains("kubectl kopiur snapshots list"), "{msg}");
}

#[test]
fn repository_underivable_explains_both_derivation_sources() {
    let msg = OpsError::RepositoryUnderivable {
        snapshot: "db-1".into(),
    }
    .to_string();
    assert!(msg.contains("status.resolved.repository"), "{msg}");
    assert!(msg.contains("ownerReference"), "{msg}");
    assert!(msg.contains("kubectl kopiur snapshot now"), "{msg}");
}

#[test]
fn cross_namespace_creds_offer_three_outs() {
    let msg = OpsError::CredsOutsideSessionNamespace {
        secret: "s3-creds".into(),
        secret_namespace: "backups".into(),
        session_namespace: "media".into(),
        blocked_by: crate::error::ProjectionBlock::OwnerNotAllowed {
            repository: "shared".into(),
        },
    }
    .to_string();
    assert!(msg.contains("\"s3-creds\""), "{msg}");
    assert!(
        msg.contains("set spec.credentialProjection.allowed: true on ClusterRepository shared"),
        "{msg}"
    );
    // The other way out: stop asking for the copy and place the Secret.
    assert!(
        msg.contains("turn spec.credentialProjection.enabled off on the SnapshotPolicy"),
        "{msg}"
    );
    assert!(
        msg.contains("create Secret \"s3-creds\" in namespace media yourself"),
        "{msg}"
    );
    assert!(msg.contains("namespace backups"), "{msg}");
    assert!(
        msg.contains("cannot load a Secret from another namespace"),
        "{msg}"
    );
    assert!(msg.contains("--local"), "{msg}");
}

#[test]
fn cluster_repo_secret_without_namespace_names_the_field() {
    let msg = OpsError::ClusterRepoSecretNamespaceMissing {
        field: "secretRef.namespace",
        secret: "creds".into(),
        repository: "nas".into(),
    }
    .to_string();
    assert!(msg.contains("ClusterRepository \"nas\""), "{msg}");
    assert!(msg.contains("secretRef.namespace"), "{msg}");
}

#[test]
fn operator_namespace_unresolvable_names_the_configmap_and_the_discovery_rule() {
    let msg = OpsError::OperatorNamespaceUnresolvable {
        repository: "nas".into(),
        needed_for: "its tls.caBundleRef ConfigMap \"internal-ca\"".into(),
        why: "no Deployment matches the controller labels".into(),
        fix: "is the kopiur operator installed?".into(),
    }
    .to_string();
    assert!(msg.contains("\"nas\""), "{msg}");
    assert!(msg.contains("\"internal-ca\""), "{msg}");
    // The user must learn WHERE a ClusterRepository's bundle lives and HOW the
    // CLI finds that namespace.
    assert!(msg.contains("KOPIUR_NAMESPACE"), "{msg}");
    assert!(msg.contains("controller"), "{msg}");
    assert!(
        msg.contains("Fix: is the kopiur operator installed?"),
        "{msg}"
    );
}

#[test]
fn ca_bundle_unresolvable_names_the_cause_and_the_fix() {
    let msg = OpsError::CaBundleUnresolvable {
        field: "tls.caBundleRef",
        repository: "nas".into(),
        detail: "ConfigMap team-a/internal-ca has no key \"ca.crt\"".into(),
        fix: "add the PEM CA bundle under that key".into(),
    }
    .to_string();
    assert!(msg.contains("\"nas\""), "{msg}");
    assert!(msg.contains("team-a/internal-ca"), "{msg}");
    assert!(msg.contains("tls.caBundleRef"), "{msg}");
    assert!(msg.contains("Fix: add the PEM CA bundle"), "{msg}");
}

#[test]
fn session_pod_failure_and_timeout_point_at_pods_and_doctor() {
    let failed = OpsError::SessionPodFailed {
        job: "kopiur-browse-nas-abc123".into(),
        namespace: "media".into(),
        detail: "repository not initialized".into(),
    }
    .to_string();
    assert!(failed.contains("kopiur-browse-nas-abc123"), "{failed}");
    assert!(failed.contains("repository not initialized"), "{failed}");
    assert!(failed.contains("kubectl kopiur doctor"), "{failed}");

    let timeout = OpsError::SessionNotReady {
        job: "kopiur-browse-nas-abc123".into(),
        after: "2m".into(),
    }
    .to_string();
    assert!(timeout.contains("timed out after 2m"), "{timeout}");
    assert!(
        timeout.contains("batch.kubernetes.io/job-name=kopiur-browse-nas-abc123"),
        "{timeout}"
    );
}

#[test]
fn session_exec_failure_quotes_stderr_and_reassures_read_only() {
    let msg = OpsError::SessionExec {
        what: "show kdeadbeef".into(),
        stderr: "object not found".into(),
    }
    .to_string();
    assert!(msg.contains("object not found"), "{msg}");
    assert!(msg.contains("read-only"), "{msg}");
    assert!(msg.contains("session end"), "{msg}");
}

#[test]
fn path_errors_teach_the_path_grammar() {
    let invalid = OpsError::InvalidPath {
        path: "../etc/passwd".into(),
        reason: "`..` components are not allowed".into(),
    }
    .to_string();
    assert!(
        invalid.contains("relative to the snapshot root"),
        "{invalid}"
    );

    let missing = OpsError::PathNotFound {
        path: "sub/missing.txt".into(),
    }
    .to_string();
    assert!(
        missing.contains("does not exist in this snapshot"),
        "{missing}"
    );
    assert!(missing.contains("kubectl kopiur ls"), "{missing}");

    let dir = OpsError::IsADirectory { path: "sub".into() }.to_string();
    assert!(dir.contains("is a directory"), "{dir}");
    assert!(dir.contains("ls <snapshot> sub"), "{dir}");

    let link = OpsError::NotAFile {
        path: "link".into(),
        entry_type: "s".into(),
    }
    .to_string();
    assert!(link.contains("not a regular file"), "{link}");
}

#[test]
fn missing_catalog_entry_is_actionable() {
    let gone = OpsError::SnapshotMissingInRepo { id: "kdead".into() }.to_string();
    assert!(gone.contains("kdead"), "{gone}");
    assert!(gone.contains("expired by retention"), "{gone}");
}

#[test]
fn unexpected_kopia_output_is_reported_as_a_compat_bug() {
    let msg = OpsError::UnexpectedKopiaOutput {
        what: "directory manifest kabc".into(),
        detail: "stream marker was \"kopia:other\"".into(),
    }
    .to_string();
    assert!(msg.contains("directory manifest kabc"), "{msg}");
    assert!(msg.contains("version mismatch"), "{msg}");
    assert!(
        msg.contains("github.com/home-operations/kopiur/issues"),
        "{msg}"
    );
}

#[test]
fn stream_io_names_what_was_being_copied_and_how_to_recover() {
    let msg = OpsError::StreamIo {
        what: "streaming sub/b.txt from the session pod".into(),
        source: std::io::Error::other("broken pipe"),
    }
    .to_string();
    assert!(
        msg.contains("I/O error while streaming sub/b.txt from the session pod"),
        "{msg}"
    );
    assert!(msg.contains("broken pipe"), "{msg}");
    // Repo convention: every message ends in an actionable Fix clause.
    assert!(msg.contains("Fix: retry the command"), "{msg}");
    assert!(msg.contains("`kubectl kopiur doctor`"), "{msg}");
}
