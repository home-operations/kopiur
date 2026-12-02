use super::*;

use kopiur_api::Snapshot;
use kopiur_api::backend::Backend;
use kopiur_api::common::{Encryption, RepositoryKind};

use crate::error::{OpsError, ProjectionBlock};

fn snap(v: serde_json::Value) -> Snapshot {
    serde_json::from_value(v).expect("snapshot fixture")
}

#[test]
fn kopia_id_extracted_from_a_succeeded_snapshot() {
    let s = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "db-1", "namespace": "media" },
        "spec": {},
        "status": {
            "phase": "Succeeded",
            "snapshot": {
                "kopiaSnapshotID": "kdeadbeef",
                "identity": { "username": "db", "hostname": "media", "sourcePath": "/data" }
            }
        }
    }));
    assert_eq!(kopia_id_of(&s).unwrap(), "kdeadbeef");
}

#[test]
fn running_or_statusless_snapshot_is_not_browsable_with_the_phase_named() {
    let running = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "db-1", "namespace": "media" },
        "spec": {},
        "status": { "phase": "Running" }
    }));
    let msg = kopia_id_of(&running).unwrap_err().to_string();
    assert!(msg.contains("phase is Running"), "{msg}");

    let bare = snap(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "db-2", "namespace": "media" },
        "spec": {}
    }));
    let msg = kopia_id_of(&bare).unwrap_err().to_string();
    assert!(msg.contains("no status yet"), "{msg}");
}

fn repo_handle(kind: RepositoryKind, ns: Option<&str>, secret_ns: Option<&str>) -> RepoHandle {
    use kopiur_api::backend::S3Backend;
    use kopiur_api::common::SecretKeyRef;
    RepoHandle {
        kind,
        name: "nas".into(),
        uid: "u1".into(),
        namespace: ns.map(str::to_string),
        execution: kopiur_api::ExecutionMode::InNamespace,
        backend: Backend::S3(S3Backend {
            bucket: "b".into(),
            prefix: None,
            endpoint: None,
            region: None,
            auth: None,
            tls: None,
        }),
        encryption: Encryption {
            password_secret_ref: SecretKeyRef {
                name: "creds".into(),
                key: Some("KOPIA_PASSWORD".into()),
                namespace: secret_ns.map(str::to_string),
            },
        },
        mover_defaults: None,
    }
}

fn target(repo: RepoHandle, projection: SessionProjection) -> BrowseTarget {
    BrowseTarget {
        snapshot: "db-1".into(),
        namespace: "media".into(),
        session_namespace: "media".into(),
        kopia_snapshot_id: "kdead".into(),
        repo,
        ca_bundle_pem: None,
        projection,
    }
}

const JOB: &str = "kopiur-browse-nas-0123abcd";

/// A Central ClusterRepository's session runs in the operator namespace,
/// where its Secrets are: they load directly, and one that is anywhere
/// else is refused, never copied. Copying it is exactly what
/// `execution.mode: Central` promises not to do.
#[test]
fn a_central_repositorys_session_never_asks_for_a_copied_secret() {
    let central = |secret_ns: &str| {
        let mut repo = repo_handle(RepositoryKind::ClusterRepository, None, Some(secret_ns));
        repo.execution = kopiur_api::ExecutionMode::Central;
        assert!(central_session(&repo));
        let mut t = target(
            repo,
            // Both projection gates open: they must not matter.
            SessionProjection {
                allowed: true,
                opted_in: true,
            },
        );
        t.session_namespace = "kopiur-system".into();
        t
    };
    // The Secret is where the session runs.
    assert_eq!(
        session_creds(&central("kopiur-system"), JOB).unwrap(),
        vec![SessionCreds::Direct("creds".into())]
    );
    // The Secret is in the Snapshot's namespace, or anywhere else.
    for elsewhere in ["media", "secrets"] {
        match session_creds(&central(elsewhere), JOB) {
            Err(OpsError::CredsOutsideSessionNamespace {
                session_namespace,
                blocked_by: ProjectionBlock::CentralExecution { repository },
                ..
            }) => {
                assert_eq!(session_namespace, "kopiur-system");
                assert_eq!(repository, "nas");
            }
            other => panic!("expected a CentralExecution refusal, got {other:?}"),
        }
    }

    // Every other repository's session runs beside the Snapshot.
    assert!(!central_session(&repo_handle(
        RepositoryKind::ClusterRepository,
        None,
        Some("kopiur-system")
    )));
    let mut namespaced = repo_handle(RepositoryKind::Repository, Some("media"), None);
    // A namespaced Repository has no `execution`; a stray value moves nothing.
    namespaced.execution = kopiur_api::ExecutionMode::Central;
    assert!(!central_session(&namespaced));
}
const BOTH: SessionProjection = SessionProjection {
    allowed: true,
    opted_in: true,
};

#[test]
fn same_namespace_secret_loads_directly() {
    let t = target(
        repo_handle(RepositoryKind::Repository, Some("media"), None),
        SessionProjection::default(),
    );
    assert_eq!(
        session_creds(&t, JOB).unwrap(),
        vec![SessionCreds::Direct("creds".into())]
    );
}

#[test]
fn a_namespaced_repository_elsewhere_is_refused_without_offering_projection() {
    // Repository in `backups`, session (snapshot) in `media`: the secret
    // falls back to the repository's namespace, which the session pod
    // cannot envFrom, and only a ClusterRepository may project.
    let t = target(
        repo_handle(RepositoryKind::Repository, Some("backups"), None),
        BOTH,
    );
    let err = session_creds(&t, JOB).unwrap_err();
    assert!(matches!(
        err,
        OpsError::CredsOutsideSessionNamespace {
            blocked_by: ProjectionBlock::NotAClusterRepository,
            ..
        }
    ));
    let msg = err.to_string();
    assert!(msg.contains("namespace backups"), "{msg}");
    assert!(msg.contains("--local"), "{msg}");
}

#[test]
fn a_cluster_repository_secret_elsewhere_is_projected_when_both_gates_hold() {
    let t = target(
        repo_handle(RepositoryKind::ClusterRepository, None, Some("kopiur")),
        BOTH,
    );
    assert_eq!(
        session_creds(&t, JOB).unwrap(),
        vec![SessionCreds::Projected {
            source_namespace: "kopiur".into(),
            source_name: "creds".into(),
            copy_name: format!("{JOB}-creds-0"),
        }]
    );
}

#[test]
fn each_closed_gate_is_named_in_the_refusal() {
    let repo = || repo_handle(RepositoryKind::ClusterRepository, None, Some("kopiur"));
    let owner_closed = session_creds(
        &target(
            repo(),
            SessionProjection {
                allowed: false,
                opted_in: true,
            },
        ),
        JOB,
    )
    .unwrap_err();
    assert!(matches!(
        &owner_closed,
        OpsError::CredsOutsideSessionNamespace {
            blocked_by: ProjectionBlock::OwnerNotAllowed { repository },
            ..
        } if repository == "nas"
    ));
    assert!(
        owner_closed
            .to_string()
            .contains("spec.credentialProjection.allowed"),
        "{owner_closed}"
    );

    let consumer_closed = session_creds(
        &target(
            repo(),
            SessionProjection {
                allowed: true,
                opted_in: false,
            },
        ),
        JOB,
    )
    .unwrap_err();
    assert!(matches!(
        &consumer_closed,
        OpsError::CredsOutsideSessionNamespace {
            blocked_by: ProjectionBlock::ConsumerNotOptedIn { snapshot },
            ..
        } if snapshot == "db-1"
    ));
    assert!(
        consumer_closed
            .to_string()
            .contains("spec.credentialProjection.enabled"),
        "{consumer_closed}"
    );
}

#[test]
fn a_cluster_repository_secret_pinned_to_the_session_namespace_loads_directly() {
    let t = target(
        repo_handle(RepositoryKind::ClusterRepository, None, Some("media")),
        SessionProjection::default(),
    );
    assert_eq!(
        session_creds(&t, JOB).unwrap(),
        vec![SessionCreds::Direct("creds".into())]
    );
    // No namespace at all on a cluster repo ref: names the CRD field.
    let t = target(
        repo_handle(RepositoryKind::ClusterRepository, None, None),
        BOTH,
    );
    let msg = session_creds(&t, JOB).unwrap_err().to_string();
    assert!(msg.contains("secretRef.namespace"), "{msg}");
}

#[test]
fn a_snapshot_opted_in_only_when_its_run_pinned_projection_on() {
    let with = |resolved: serde_json::Value| {
        snap(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "metadata": { "name": "db-1", "namespace": "media" },
            "spec": {},
            "status": { "resolved": resolved }
        }))
    };
    assert!(snapshot_opted_in(&with(
        serde_json::json!({ "credentialProjection": { "enabled": true } })
    )));
    assert!(!snapshot_opted_in(&with(
        serde_json::json!({ "credentialProjection": { "enabled": false } })
    )));
    assert!(
        !snapshot_opted_in(&with(serde_json::json!({}))),
        "no pin is no"
    );
}

#[test]
fn the_copy_name_is_the_one_the_operator_writes() {
    // The session Job and the operator agree on the name through one
    // shared function; this pins that the session uses it, per source.
    assert_eq!(
        kopiur_api::creds::browse_session_copy_name(JOB, 1),
        format!("{JOB}-creds-1")
    );
}

#[test]
fn a_known_operator_namespace_bypasses_the_cluster_lookup() {
    assert_eq!(
        known_operator_namespace(&OperatorNamespace::Known("kopiur-system".into())),
        Some("kopiur-system")
    );
    // Discovery must NOT resolve to a default here: returning None is what
    // sends `resolve_ca_bundle` to the fail-closed cluster lookup.
    assert_eq!(
        known_operator_namespace(&OperatorNamespace::DiscoverFromControllerDeployment),
        None
    );
}
