use super::*;

use std::time::Duration;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;

use kopiur_api::common::RepositoryKind;
use kopiur_api::consts::{
    SESSION_CREDS_LABEL, SESSION_CREDS_PROJECTED, SESSION_LABEL, SESSION_REPO_LABEL,
    SESSION_SNAPSHOT_ANNOTATION,
};
use kopiur_mover::jobs;
use kopiur_mover::workspec::Operation;

use crate::browse::resolve::{BrowseTarget, RepoHandle, SessionCreds};
use crate::ctx::OpsCtx;
use crate::error::OpsError;

mod wait;

/// #725: a browse session loaded the password through `envFrom` alone, so
/// a custom `passwordSecretRef.key` never became `KOPIA_PASSWORD`. The key
/// follows the name the pod loads — here the operator's projected copy.
#[test]
fn session_env_from_keys_a_custom_password_key() {
    let enc = |key: Option<&str>| -> kopiur_api::common::Encryption {
        serde_json::from_value(serde_json::json!({
            "passwordSecretRef": { "name": "creds", "key": key }
        }))
        .unwrap()
    };
    let creds = vec![
        SessionCreds::Projected {
            source_namespace: "kopiur".into(),
            source_name: "creds".into(),
            copy_name: "kopiur-browse-nas-0123abcd-creds-0".into(),
        },
        SessionCreds::Direct("s3-keys".into()),
    ];
    let out = session_env_from(&creds, &enc(Some("KOPIUR_PASSWORD")));
    assert_eq!(
        out,
        vec![
            jobs::CredsEnvFrom::plain("kopiur-browse-nas-0123abcd-creds-0")
                .with_password_key(Some("KOPIUR_PASSWORD")),
            jobs::CredsEnvFrom::plain("s3-keys"),
        ]
    );
    // The default key needs no explicit env var.
    assert!(jobs::creds_password_env(&session_env_from(&creds, &enc(None))).is_empty());
}

#[test]
fn session_job_name_is_deterministic_distinct_and_short() {
    let a = session_job_name(RepositoryKind::Repository, Some("media"), "nas");
    let b = session_job_name(RepositoryKind::Repository, Some("media"), "nas");
    assert_eq!(a, b, "deterministic — a rerun finds the warm session");
    assert!(a.starts_with("kopiur-browse-nas-"), "{a}");

    // Same name, different kind/namespace → different Job.
    let c = session_job_name(RepositoryKind::ClusterRepository, None, "nas");
    let d = session_job_name(RepositoryKind::Repository, Some("other"), "nas");
    assert_ne!(a, c);
    assert_ne!(a, d);
    assert_ne!(c, d);

    // A maximal CRD name stays comfortably under the pod-name budget.
    let long = "x".repeat(253);
    let e = session_job_name(RepositoryKind::Repository, Some("media"), &long);
    assert!(e.len() <= 52, "{} chars: {e}", e.len());
}

#[test]
fn a_browse_session_takes_pod_annotations_but_never_pod_labels() {
    // The asymmetry is deliberate and load-bearing: a Kueue queue-name on an
    // interactive session pod would park a human's `kubectl kopiur browse`
    // behind the nightly backup queue.
    let defaults: kopiur_api::common::MoverDefaults = serde_json::from_value(serde_json::json!({
        "podLabels": { "kueue.x-k8s.io/queue-name": "backups" },
        "podAnnotations": { "sidecar.istio.io/inject": "false" },
    }))
    .expect("valid moverDefaults");

    let meta = session_pod_metadata(Some(&defaults));
    assert_eq!(
        meta.pod_labels, None,
        "a Kueue queue-name must never reach an interactive session pod",
    );
    assert_eq!(
        meta.pod_annotations
            .as_ref()
            .and_then(|a| a.get("sidecar.istio.io/inject"))
            .map(String::as_str),
        Some("false"),
        "a mesh opt-out MUST reach it — an injected sidecar outlives the TTL",
    );

    // No moverDefaults at all leaves both unset.
    let bare = session_pod_metadata(None);
    assert_eq!(bare.pod_labels, None);
    assert_eq!(bare.pod_annotations, None);
}

#[test]
fn session_labels_carry_the_wire_contract_keys() {
    let labels = session_labels(RepositoryKind::Repository, "nas");
    assert_eq!(labels[SESSION_LABEL], "browse");
    assert_eq!(labels[SESSION_REPO_LABEL], "Repository-nas");
    let labels = session_labels(RepositoryKind::ClusterRepository, "shared");
    assert_eq!(labels[SESSION_REPO_LABEL], "ClusterRepository-shared");
    // Label values are clamped to the k8s 63-char limit.
    let long = session_repo_label_value(RepositoryKind::Repository, &"y".repeat(100));
    assert_eq!(long.len(), 63);
}

#[test]
fn mover_image_resolves_from_the_controller_env_or_none() {
    let dep: Deployment = serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": { "name": "kopiur" },
            "spec": {
                "selector": { "matchLabels": { "app": "kopiur" } },
                "template": { "spec": { "containers": [{
                    "name": "controller",
                    "image": "ghcr.io/home-operations/kopiur-controller:v9",
                    "env": [
                        { "name": "OTHER", "value": "x" },
                        { "name": "KOPIUR_MOVER_IMAGE", "value": "ghcr.io/home-operations/kopiur-mover:v9" }
                    ]
                }] } }
            }
        }))
        .unwrap();
    assert_eq!(
        mover_image_from_deployments(&[dep]),
        Some(MoverImage {
            image: "ghcr.io/home-operations/kopiur-mover:v9".into(),
            // No pull-secrets env on the controller → none on the session.
            pull_secrets: Vec::new(),
        })
    );
    assert_eq!(mover_image_from_deployments(&[]), None);
}

#[test]
fn mover_image_pull_secrets_resolve_from_the_controller_env() {
    // #579: a private-registry mover image needs the chart's pull secrets
    // on browse-session pods too, discovered the same way as the image.
    let dep: Deployment = serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": { "name": "kopiur" },
            "spec": {
                "selector": { "matchLabels": { "app": "kopiur" } },
                "template": { "spec": { "containers": [{
                    "name": "controller",
                    "image": "registry.example/kopiur-controller:v9",
                    "env": [
                        { "name": "KOPIUR_MOVER_IMAGE", "value": "registry.example/kopiur-mover:v9" },
                        { "name": "KOPIUR_MOVER_IMAGE_PULL_SECRETS", "value": "global-cred, regcred,global-cred" }
                    ]
                }] } }
            }
        }))
        .unwrap();
    let mover = mover_image_from_deployments(&[dep]).expect("image discovered");
    assert_eq!(mover.image, "registry.example/kopiur-mover:v9");
    assert_eq!(mover.pull_secrets, vec!["global-cred", "regcred"]);
}

#[test]
fn session_job_carries_the_resolved_pull_secrets() {
    let mover = MoverImage {
        image: "registry.example/kopiur-mover:v9".into(),
        pull_secrets: vec!["regcred".into()],
    };
    let refs = session_pull_secrets(&mover);
    assert_eq!(
        refs.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        vec!["regcred"]
    );
    assert!(session_pull_secrets(&MoverImage::from("m")).is_empty());
}

#[test]
fn terminal_job_detection_covers_complete_failed_and_deleting() {
    let job = |conds: serde_json::Value, deleting: bool| -> Job {
        let mut v = serde_json::json!({
            "apiVersion": "batch/v1",
            "kind": "Job",
            "metadata": { "name": "j" },
            "status": { "conditions": conds }
        });
        if deleting {
            v["metadata"]["deletionTimestamp"] = serde_json::json!("2026-06-11T00:00:00Z");
        }
        serde_json::from_value(v).unwrap()
    };
    assert!(!job_is_terminal(&job(serde_json::json!([]), false)));
    assert!(job_is_terminal(&job(
        serde_json::json!([{ "type": "Complete", "status": "True" }]),
        false
    )));
    assert!(job_is_terminal(&job(
        serde_json::json!([{ "type": "Failed", "status": "True" }]),
        false
    )));
    assert!(job_is_terminal(&job(serde_json::json!([]), true)));
}

#[tokio::test]
async fn joining_a_session_checks_this_snapshots_gates_too() {
    // Sessions are shared per repository, so a second snapshot may find one
    // already running. Its own refusal must still be checked, before any
    // apiserver call: this client points at nothing, so reaching it would
    // be a connection error, not the refusal. A snapshot whose run opted in,
    // of a ClusterRepository that does not allow it, is refused.
    use kopiur_api::backend::{Backend, S3Backend};
    use kopiur_api::common::{Encryption, SecretKeyRef};
    let config = kube::Config::new("http://127.0.0.1:1".parse().unwrap());
    let ctx = OpsCtx {
        client: kube::Client::try_from(config).unwrap(),
        namespace: "vaultwarden".into(),
        scope: crate::ctx::Scope::Namespace("vaultwarden".into()),
        field_manager: "test".into(),
    };
    let target = BrowseTarget {
        snapshot: "opted-in".into(),
        namespace: "vaultwarden".into(),
        session_namespace: "vaultwarden".into(),
        kopia_snapshot_id: "kdead".into(),
        repo: RepoHandle {
            kind: RepositoryKind::ClusterRepository,
            name: "rustfs".into(),
            uid: "u1".into(),
            namespace: None,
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
                    key: None,
                    namespace: Some("kopiur".into()),
                },
            },
            mover_defaults: None,
        },
        ca_bundle_pem: None,
        projection: crate::browse::resolve::SessionProjection {
            allowed: false,
            opted_in: true,
        },
    };
    let err = ExecSession::ensure(
        &ctx,
        &target,
        Duration::from_secs(60),
        &MoverImageSource::Fixed("mover".into()),
        &TracingProgress,
    )
    .await
    .err()
    .expect("an opted-in snapshot the owner does not allow must be refused");
    assert!(
        matches!(err, OpsError::CredsOutsideSessionNamespace { .. }),
        "refused before touching the apiserver, got: {err}"
    );
}

/// #893: a snapshot whose run did not opt in is self-managed, not refused, so
/// it goes on to look for (and may join) the repository's session.
#[tokio::test]
async fn a_self_managed_snapshot_is_not_refused_before_the_session_lookup() {
    use kopiur_api::backend::{Backend, S3Backend};
    use kopiur_api::common::{Encryption, SecretKeyRef};
    let config = kube::Config::new("http://127.0.0.1:1".parse().unwrap());
    let ctx = OpsCtx {
        client: kube::Client::try_from(config).unwrap(),
        namespace: "vaultwarden".into(),
        scope: crate::ctx::Scope::Namespace("vaultwarden".into()),
        field_manager: "test".into(),
    };
    let target = BrowseTarget {
        snapshot: "never-opted-in".into(),
        namespace: "vaultwarden".into(),
        session_namespace: "vaultwarden".into(),
        kopia_snapshot_id: "kdead".into(),
        repo: RepoHandle {
            kind: RepositoryKind::ClusterRepository,
            name: "rustfs".into(),
            uid: "u1".into(),
            namespace: None,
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
                    key: None,
                    namespace: Some("kopiur".into()),
                },
            },
            mover_defaults: None,
        },
        ca_bundle_pem: None,
        projection: crate::browse::resolve::SessionProjection::default(),
    };
    let err = ExecSession::ensure(
        &ctx,
        &target,
        Duration::from_secs(60),
        &MoverImageSource::Fixed("mover".into()),
        &TracingProgress,
    )
    .await
    .err()
    .expect("nothing is listening, so ensure cannot succeed");
    assert!(
        !matches!(
            err,
            OpsError::CredsOutsideSessionNamespace { .. }
                | OpsError::ClusterRepoSecretNamespaceMissing { .. }
        ),
        "a self-managed snapshot reaches the session lookup, got: {err}"
    );
}

#[test]
fn a_session_loading_a_copy_is_marked_for_the_operator() {
    let projected = [
        SessionCreds::Direct("local".into()),
        SessionCreds::Projected {
            source_namespace: "kopiur".into(),
            source_name: "creds".into(),
            copy_name: "kopiur-browse-nas-0123abcd-creds-1".into(),
        },
    ];
    let meta = session_projection_metadata(&projected, "db-1");
    assert_eq!(
        meta.labels.get(SESSION_CREDS_LABEL).map(String::as_str),
        Some(SESSION_CREDS_PROJECTED)
    );
    assert_eq!(
        meta.annotations
            .get(SESSION_SNAPSHOT_ANNOTATION)
            .map(String::as_str),
        Some("db-1")
    );
    assert_eq!(
        session_projection_metadata(&[SessionCreds::Direct("local".into())], "db-1"),
        SessionProjectionMetadata::default(),
        "a session that loads only its own namespace's Secrets asks for nothing"
    );
    let self_managed = [SessionCreds::SelfManaged {
        name: "creds".into(),
        source_namespace: Some("kopiur".into()),
    }];
    assert_eq!(
        session_projection_metadata(&self_managed, "db-1"),
        SessionProjectionMetadata::default(),
        "a self-managed Secret is the user's: the operator is asked to copy nothing"
    );
}

#[test]
fn work_spec_pins_the_ttl_and_read_only_browse_operation() {
    use kopiur_api::backend::{Backend, FilesystemBackend};
    use kopiur_api::common::{Encryption, SecretKeyRef};
    let target = BrowseTarget {
        snapshot: "db-1".into(),
        namespace: "media".into(),
        session_namespace: "media".into(),
        kopia_snapshot_id: "kdead".into(),
        repo: RepoHandle {
            kind: RepositoryKind::Repository,
            name: "nas".into(),
            uid: "u1".into(),
            namespace: Some("media".into()),
            execution: kopiur_api::ExecutionMode::InNamespace,
            backend: Backend::Filesystem(FilesystemBackend {
                path: "/repo".into(),
                volume: None,
            }),
            encryption: Encryption {
                password_secret_ref: SecretKeyRef {
                    name: "creds".into(),
                    namespace: None,
                    key: None,
                },
            },
            mover_defaults: None,
        },
        ca_bundle_pem: None,
        projection: Default::default(),
    };
    let ws = session_work_spec(&target, Duration::from_secs(1800));
    match &ws.operation {
        Operation::BrowseSession(op) => assert_eq!(op.ttl_seconds, 1800),
        other => panic!("expected BrowseSession, got {other:?}"),
    }
    assert_eq!(ws.target_ref.kind, "Repository");
    assert_eq!(ws.target_ref.name, "nas");
    assert_eq!(ws.target_ref.namespace, "media");
    // The repository connect mirrors the backend.
    let v = serde_json::to_value(&ws).unwrap();
    assert_eq!(v["repository"]["filesystem"]["path"], "/repo");
}

#[test]
fn a_pinned_mover_image_bypasses_the_cluster_lookup() {
    let pinned = MoverImage {
        image: "ghcr.io/x/mover:1.2.3".into(),
        pull_secrets: vec!["regcred".into()],
    };
    assert_eq!(
        pinned_mover_image(&MoverImageSource::Fixed(pinned.clone())),
        Some(&pinned)
    );
    // Discovery must NOT resolve to a default here: returning None is what
    // sends `resolve_mover_image` to the fail-closed cluster lookup.
    assert_eq!(
        pinned_mover_image(&MoverImageSource::DiscoverFromControllerDeployment),
        None
    );
}

#[test]
fn session_job_name_hash_is_pinned_to_the_high_32_bits_of_shared_fnv1a() {
    // `kopiur_api::naming::fnv1a` replaced a private copy; the name must not
    // move (a warm session is found by it). It deliberately keeps the HIGH 32
    // bits of the 64-bit hash, unlike `short_hash` (the low 32). Also the
    // golden for the `{kind:?}` -> `kind.kind_str()` hash-key switch.
    assert_eq!(
        session_job_name(RepositoryKind::Repository, Some("media"), "nas"),
        "kopiur-browse-nas-e60e65f3"
    );
    assert_eq!(
        session_job_name(RepositoryKind::ClusterRepository, None, "offsite-b2"),
        "kopiur-browse-offsite-b2-7501d720"
    );
}
