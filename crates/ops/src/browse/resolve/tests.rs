use super::*;

use kopiur_api::Snapshot;
use kopiur_api::common::RepositoryKind;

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
    crate::testutil::s3_repo_handle(kind, "nas", ns, secret_ns)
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
/// where its Secrets are: they load directly. One that is anywhere else is
/// never copied (`execution.mode: Central` promises that), so, as for that
/// repository's central backup mover, it is self-managed: the session loads
/// the same-named Secret someone placed in the operator namespace.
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
        assert_eq!(
            session_creds(&central(elsewhere), JOB).unwrap(),
            vec![SessionCreds::SelfManaged {
                name: "creds".into(),
                source_namespace: Some(elsewhere.into()),
                // Carried so a missing Secret is not answered with "enable
                // projection", which never applies under Central (#893).
                execution: kopiur_api::ExecutionMode::Central,
            }],
            "a Central session never asks for a copy"
        );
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

/// #893: a ClusterRepository keeps its Secret in `kopiur`, projection is off,
/// and the user copied the Secret into `media` by hand. Backups of `media`
/// use that copy; a browse session of a snapshot in `media` must too, not
/// refuse it for want of projection.
#[test]
fn a_cluster_repository_secret_elsewhere_is_self_managed_when_projection_is_off() {
    for projection in [
        SessionProjection::default(),
        SessionProjection {
            allowed: true,
            opted_in: false,
        },
    ] {
        let t = target(
            repo_handle(RepositoryKind::ClusterRepository, None, Some("kopiur")),
            projection,
        );
        assert_eq!(
            session_creds(&t, JOB).unwrap(),
            vec![SessionCreds::SelfManaged {
                name: "creds".into(),
                source_namespace: Some("kopiur".into()),
                execution: kopiur_api::ExecutionMode::InNamespace,
            }],
            "{projection:?}"
        );
    }
}

#[test]
fn a_self_managed_session_asks_for_no_projection() {
    let t = target(
        repo_handle(RepositoryKind::ClusterRepository, None, Some("kopiur")),
        SessionProjection::default(),
    );
    let creds = session_creds(&t, JOB).unwrap();
    assert_eq!(creds[0].env_from_name(), "creds", "the user's own Secret");
    assert_eq!(
        crate::browse::session::session_projection_metadata(&creds, "db-1"),
        crate::browse::session::SessionProjectionMetadata::default(),
        "the operator is not asked to copy anything"
    );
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
    // Repository in `backups`, session (snapshot) in `media`, and the run
    // opted into projection: the secret falls back to the repository's
    // namespace, which the session pod cannot envFrom, and only a
    // ClusterRepository may project.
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
    // Both ways out: keep them together, or stop asking for the copy.
    assert!(msg.contains("keep the Repository and its Secret"), "{msg}");
    assert!(
        msg.contains("turn spec.credentialProjection.enabled off on the SnapshotPolicy"),
        "{msg}"
    );
    assert!(
        msg.contains("create Secret \"creds\" in namespace media yourself"),
        "{msg}"
    );

    // Without the opt-in it is self-managed, as that run's backup was.
    let t = target(
        repo_handle(RepositoryKind::Repository, Some("backups"), None),
        SessionProjection::default(),
    );
    assert_eq!(
        session_creds(&t, JOB).unwrap(),
        vec![SessionCreds::SelfManaged {
            name: "creds".into(),
            source_namespace: Some("backups".into()),
            execution: kopiur_api::ExecutionMode::InNamespace,
        }]
    );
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

/// The run opted in, so it asked for the operator's copy, and the owner does
/// not allow one: refused, never quietly downgraded to a self-managed Secret
/// (the backup of that run was refused too). The message names both ways out.
#[test]
fn an_opted_in_snapshot_the_owner_does_not_allow_is_refused_naming_both_remedies() {
    let owner_closed = session_creds(
        &target(
            repo_handle(RepositoryKind::ClusterRepository, None, Some("kopiur")),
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
    let msg = owner_closed.to_string();
    assert!(msg.contains("spec.credentialProjection.allowed"), "{msg}");
    assert!(msg.contains("spec.credentialProjection.enabled"), "{msg}");
    assert!(
        msg.contains("create Secret \"creds\" in namespace media"),
        "{msg}"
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
    // No namespace at all on a cluster repo ref, and a copy asked for:
    // nothing to copy from, so it names the CRD field.
    let t = target(
        repo_handle(RepositoryKind::ClusterRepository, None, None),
        BOTH,
    );
    let msg = session_creds(&t, JOB).unwrap_err().to_string();
    assert!(msg.contains("secretRef.namespace"), "{msg}");
    // No copy asked for: the same-named Secret here, as for a backup.
    let t = target(
        repo_handle(RepositoryKind::ClusterRepository, None, None),
        SessionProjection::default(),
    );
    assert_eq!(
        session_creds(&t, JOB).unwrap(),
        vec![SessionCreds::SelfManaged {
            name: "creds".into(),
            source_namespace: None,
            execution: kopiur_api::ExecutionMode::InNamespace,
        }]
    );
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

#[test]
fn a_session_opens_with_the_password_of_its_route() {
    let repo = |spec: serde_json::Value| -> kopiur_api::Repository {
        serde_json::from_value(serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Repository",
            "metadata": { "name": "nas", "namespace": "media" },
            "spec": spec,
        }))
        .unwrap()
    };
    let direct = repo(serde_json::json!({
        "backend": { "s3": { "bucket": "b" } },
        "encryption": { "passwordSecretRef": { "name": "pw", "key": "KOPIA_PASSWORD" } },
    }));
    let opened = RepoHandle::open(AnyRepository::from(&direct)).unwrap();
    assert_eq!(opened.route.credentials().password().name, "pw");
    assert_eq!(opened.remapped_password_key(), None);

    let server = repo(serde_json::json!({ "backend": { "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "u", "hostname": "h",
                   "passwordSecretRef": { "name": "login", "key": "pass" } },
    } } }));
    let opened = RepoHandle::open(AnyRepository::from(&server)).unwrap();
    assert_eq!(opened.route.credentials().password().name, "login");
    assert_eq!(opened.remapped_password_key(), Some("pass"));

    let unreadable = repo(serde_json::json!({ "backend": { "s3": { "bucket": "b" } } }));
    let err = RepoHandle::open(AnyRepository::from(&unreadable))
        .err()
        .expect("no password");
    assert_eq!(err.kind(), crate::error::OpsErrorKind::Invalid);
    let msg = err.to_string();
    assert!(
        msg.contains("\"nas\"") && msg.contains("Fix: set spec.encryption"),
        "{msg}"
    );
}

fn server_repository(unique_id: &str, annotations: serde_json::Value) -> kopiur_api::Repository {
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION, "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "media", "annotations": annotations },
        "spec": { "backend": { "kopiaServer": {
            "url": "https://kopia:51515",
            "login": { "username": "u", "hostname": "h",
                       "passwordSecretRef": { "name": "login", "namespace": "payroll" } } } } },
        "status": { "phase": "Ready", "uniqueId": unique_id } }))
    .unwrap()
}

/// A session, and `--local` too, sends the login's password to the URL. So it asks the
/// same as a backup does before it opens a repository.
#[test]
fn nothing_is_opened_at_a_url_the_repository_has_not_connected_to() {
    let key = kopiur_api::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
    let acknowledged = serde_json::json!({ key: "https://kopia:51515" });
    let old = "kopia-server:https://old:51515";
    for (repo, says) in [
        (server_repository(old, serde_json::json!({})), key),
        (server_repository(old, acknowledged), "no connect"),
    ] {
        let err = RepoHandle::open(AnyRepository::from(&repo))
            .err()
            .expect("refused");
        assert_eq!(err.kind(), crate::error::OpsErrorKind::Invalid);
        assert!(err.to_string().contains(says), "{says}: {err}");
    }
    let here = server_repository("kopia-server:https://kopia:51515", serde_json::json!({}));
    assert!(RepoHandle::open(AnyRepository::from(&here)).is_ok());
}

/// `--local` reads with the caller's own rights, which may reach every namespace. A
/// Repository behind a server names a Secret of `payroll`; its movers would load the one
/// in its own namespace, and so does `--local`.
#[test]
fn a_repository_cannot_point_local_at_another_namespaces_secret() {
    let server = server_repository("kopia-server:https://kopia:51515", serde_json::json!({}));
    let refs = RepoHandle::open(AnyRepository::from(&server))
        .unwrap()
        .credential_refs();
    let found = |refs: &[kopiur_api::creds::CredsSecretRef]| {
        (refs[0].name.clone(), refs[0].namespace.clone().unwrap())
    };
    assert_eq!(found(&refs), ("login".to_string(), "media".to_string()));

    // Direct storage, and a ClusterRepository, are read where they say.
    let password =
        serde_json::json!({ "passwordSecretRef": { "name": "pw", "namespace": "vault" } });
    let direct: kopiur_api::Repository = serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION, "kind": "Repository",
        "metadata": { "name": "nas", "namespace": "media" },
        "spec": { "backend": { "s3": { "bucket": "b" } }, "encryption": password } }))
    .unwrap();
    let refs = RepoHandle::open(AnyRepository::from(&direct))
        .unwrap()
        .credential_refs();
    assert_eq!(found(&refs), ("pw".to_string(), "vault".to_string()));
    let mut cluster = serde_json::to_value(&server).unwrap();
    cluster["kind"] = serde_json::json!("ClusterRepository");
    cluster["spec"]["allowedNamespaces"] = serde_json::json!({ "all": true });
    let cluster: kopiur_api::ClusterRepository = serde_json::from_value(cluster).unwrap();
    let refs = RepoHandle::open(AnyRepository::from(&cluster))
        .unwrap()
        .credential_refs();
    assert_eq!(found(&refs), ("login".to_string(), "payroll".to_string()));
}
