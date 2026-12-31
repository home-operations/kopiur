use super::*;

const REPO_UID: &str = "crepo-uid";

fn job(annotations: serde_json::Value, owner_uid: &str) -> Job {
    serde_json::from_value(serde_json::json!({
        "metadata": {
            "name": "kopiur-browse-rustfs-0123abcd",
            "namespace": "vaultwarden",
            "uid": "job-uid",
            "annotations": annotations,
            "ownerReferences": [{
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "ClusterRepository",
                "name": "rustfs",
                "uid": owner_uid,
                "controller": true
            }]
        }
    }))
    .expect("job fixture")
}

fn typed<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).expect("fixture")
}

fn snapshot_in(kind: &str, repository: &str, projection: serde_json::Value) -> Snapshot {
    let mut resolved = serde_json::json!({
        "repository": { "kind": kind, "name": repository }
    });
    if !projection.is_null() {
        resolved["credentialProjection"] = projection;
    }
    typed(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": "vaultwarden-1", "namespace": "vaultwarden" },
        "spec": {},
        "status": { "resolved": resolved }
    }))
}

fn snapshot(projection: serde_json::Value) -> Snapshot {
    snapshot_in("ClusterRepository", "rustfs", projection)
}

fn repo(allowed: bool, namespaces: serde_json::Value) -> ClusterRepository {
    let creds = serde_json::json!({ "name": "kopia-rustfs-creds", "namespace": "kopiur" });
    typed(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": "rustfs", "uid": REPO_UID },
        "spec": {
            "backend": { "s3": { "bucket": "b", "auth": { "secretRef": creds } } },
            "encryption": { "passwordSecretRef": {
                "name": "kopia-rustfs-creds", "key": "KOPIA_PASSWORD", "namespace": "kopiur"
            } },
            "credentialProjection": { "allowed": allowed },
            "allowedNamespaces": namespaces
        }
    }))
}

fn opted_in() -> serde_json::Value {
    serde_json::json!({ "enabled": true })
}

fn all() -> serde_json::Value {
    serde_json::json!({ "all": true })
}

fn annotated() -> serde_json::Value {
    serde_json::json!({ SESSION_SNAPSHOT_ANNOTATION: "vaultwarden-1" })
}

#[test]
fn a_session_of_an_opted_in_snapshot_gets_the_repositorys_secrets() {
    let refs = session_gates(
        &job(annotated(), REPO_UID),
        "vaultwarden",
        &snapshot(opted_in()),
        &repo(true, all()),
        Some(&BTreeMap::new()),
    )
    .unwrap();
    assert_eq!(
        refs,
        vec![CredsSecretRef {
            name: "kopia-rustfs-creds".into(),
            namespace: Some("kopiur".into()),
        }]
    );
}

#[test]
fn each_closed_gate_refuses_with_its_own_fix() {
    let j = job(annotated(), REPO_UID);
    let labels = BTreeMap::new();
    let gates = |snap: &Snapshot, r: &ClusterRepository, job: &Job| {
        session_gates(job, "vaultwarden", snap, r, Some(&labels)).unwrap_err()
    };
    assert_eq!(
        gates(&snapshot(opted_in()), &repo(false, all()), &j),
        Refusal::OwnerNotAllowed {
            repository: "rustfs".into()
        }
    );
    assert_eq!(
        gates(
            &snapshot(serde_json::json!({ "enabled": false })),
            &repo(true, all()),
            &j
        ),
        Refusal::ConsumerNotOptedIn {
            snapshot: "vaultwarden-1".into()
        }
    );
    assert_eq!(
        gates(&snapshot(serde_json::Value::Null), &repo(true, all()), &j),
        Refusal::ConsumerNotOptedIn {
            snapshot: "vaultwarden-1".into()
        },
        "a snapshot with no pin never opted in"
    );
    assert_eq!(
        gates(
            &snapshot(opted_in()),
            &repo(true, serde_json::json!({ "list": ["media"] })),
            &j
        ),
        Refusal::NamespaceNotAllowed {
            namespace: "vaultwarden".into(),
            repository: "rustfs".into()
        }
    );
    assert_eq!(
        gates(
            &snapshot(opted_in()),
            &repo(true, all()),
            &job(annotated(), "another-uid")
        ),
        Refusal::NotThisRepository {
            repository: "rustfs".into()
        },
        "a same-named repository recreated since is not the one the session holds"
    );
    for refusal in [
        Refusal::OwnerNotAllowed {
            repository: "rustfs".into(),
        },
        Refusal::ConsumerNotOptedIn {
            snapshot: "vaultwarden-1".into(),
        },
    ] {
        assert!(refusal.message().contains("Fix:"), "{}", refusal.message());
    }
}

#[test]
fn the_snapshot_must_live_in_the_repository_that_owns_the_job() {
    let j = job(annotated(), REPO_UID);
    assert_eq!(
        session_repository(&j, &snapshot(opted_in())).unwrap(),
        "rustfs"
    );
    let elsewhere = snapshot_in("ClusterRepository", "other", opted_in());
    assert_eq!(
        session_repository(&j, &elsewhere).unwrap_err(),
        Refusal::NotThisRepository {
            repository: "other".into()
        }
    );
    let namespaced = snapshot_in("Repository", "nas", opted_in());
    assert_eq!(
        session_repository(&j, &namespaced).unwrap_err(),
        Refusal::NotAClusterRepository {
            snapshot: "vaultwarden-1".into()
        }
    );
}

#[test]
fn the_copy_is_owned_by_the_session_job_and_named_as_the_job_asks() {
    let j = job(annotated(), REPO_UID);
    let owner = copy_owner(&j);
    assert_eq!(
        (owner.kind.as_str(), owner.api_version.as_str()),
        ("Job", "batch/v1")
    );
    assert_eq!(owner.uid, "job-uid");
    assert_eq!(owner.controller, Some(true));
    // The longest session Job name kopiur_ops builds is 47 characters; its
    // copies must be named exactly what the Job's envFrom loads.
    let longest = format!("kopiur-browse-{}-0123abcd", "r".repeat(24));
    for idx in 0..=kopiur_api::creds::MAX_CREDS_IDX {
        assert_eq!(
            CredsPrefix::browse_session(&longest).secret_name(idx),
            kopiur_api::creds::browse_session_copy_name(&longest, idx)
        );
    }
}

#[test]
fn the_refusal_on_the_job_is_written_only_when_it_changes() {
    let mut j = job(annotated(), REPO_UID);
    let set = refusal_patch(&j, Some("no")).expect("an absent reason is written");
    assert_eq!(
        set["metadata"]["annotations"][SESSION_CREDS_REFUSED_ANNOTATION],
        "no"
    );
    j.metadata
        .annotations
        .get_or_insert_with(Default::default)
        .insert(SESSION_CREDS_REFUSED_ANNOTATION.into(), "no".into());
    assert_eq!(
        refusal_patch(&j, Some("no")),
        None,
        "the same reason is left alone"
    );
    let cleared = refusal_patch(&j, None).expect("a stale reason is cleared");
    assert!(cleared["metadata"]["annotations"][SESSION_CREDS_REFUSED_ANNOTATION].is_null());
    assert_eq!(
        refusal_patch(&job(annotated(), REPO_UID), None),
        None,
        "nothing to clear"
    );
}

#[test]
fn a_refused_session_is_checked_again_so_fixing_a_gate_lets_it_start() {
    // Nothing the gates read is watched; a refusal re-checks on a timer
    // while the session lives, so allowing it lets the waiting pod start.
    assert_eq!(after_refusal(), Action::requeue(REFUSAL_RECHECK));
    assert!(REFUSAL_RECHECK <= std::time::Duration::from_secs(30));
}

#[test]
fn a_finished_or_deleted_session_needs_nothing() {
    let mut j = job(annotated(), REPO_UID);
    assert!(!job_is_done(&j));
    j.status = Some(
        serde_json::from_value(serde_json::json!({
            "conditions": [{ "type": "Complete", "status": "True" }]
        }))
        .unwrap(),
    );
    assert!(job_is_done(&j));
    let mut deleting = job(annotated(), REPO_UID);
    deleting.metadata.deletion_timestamp =
        Some(serde_json::from_value(serde_json::json!("2026-10-11T12:00:00Z")).unwrap());
    assert!(job_is_done(&deleting));
}

#[test]
fn a_kopia_servers_login_secret_is_copied_like_a_repository_password() {
    let server = |login: serde_json::Value| -> ClusterRepository {
        typed(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "ClusterRepository",
            "metadata": { "name": "rustfs", "uid": REPO_UID },
            "spec": {
                "backend": { "kopiaServer": { "url": "https://kopia:51515", "login": login } },
                "credentialProjection": { "allowed": true },
                "allowedNamespaces": all()
            }
        }))
    };
    let gates = |r: &ClusterRepository| {
        session_gates(
            &job(annotated(), REPO_UID),
            "vaultwarden",
            &snapshot(opted_in()),
            r,
            Some(&BTreeMap::new()),
        )
    };
    let password = serde_json::json!({ "name": "kopia-login", "namespace": "kopiur" });
    let refs = gates(&server(serde_json::json!({
        "username": "kopiur", "hostname": "home", "passwordSecretRef": password
    })));
    assert_eq!(
        refs,
        Ok(vec![CredsSecretRef {
            name: "kopia-login".into(),
            namespace: Some("kopiur".into()),
        }])
    );
    // A login kopia would refuse is said, and nothing is copied for it.
    let refused = gates(&server(serde_json::json!({
        "username": "Not Allowed", "hostname": "home", "passwordSecretRef": password
    })))
    .unwrap_err();
    assert!(
        matches!(refused, Refusal::RepositoryUnusable { .. }),
        "{refused:?}"
    );
    assert!(
        refused.message().contains("username"),
        "{}",
        refused.message()
    );
}

/// The copy goes to a pod that logs in at the URL, so the URL is checked like for a backup.
#[test]
fn no_password_is_copied_for_a_url_that_was_not_connected_to() {
    let key = kopiur_api::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
    let gates = |unique_id: &str, annotations: serde_json::Value| {
        let password = serde_json::json!({ "name": "kopia-login", "namespace": "kopiur" });
        let repo: ClusterRepository = typed(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "ClusterRepository",
            "metadata": { "name": "rustfs", "uid": REPO_UID, "annotations": annotations },
            "spec": {
                "backend": { "kopiaServer": { "url": "https://kopia:51515", "login": {
                    "username": "kopiur", "hostname": "home", "passwordSecretRef": password } } },
                "credentialProjection": { "allowed": true },
                "allowedNamespaces": all()
            },
            "status": { "phase": "Ready", "uniqueId": unique_id }
        }));
        session_gates(
            &job(annotated(), REPO_UID),
            "vaultwarden",
            &snapshot(opted_in()),
            &repo,
            Some(&BTreeMap::new()),
        )
    };
    let old = "kopia-server:https://old:51515";
    let acknowledged = serde_json::json!({ key: "https://kopia:51515" });
    for (annotations, says) in [(serde_json::json!({}), key), (acknowledged, "no connect")] {
        let refused = gates(old, annotations).unwrap_err();
        assert!(
            matches!(refused, Refusal::RepositoryUnusable { .. }),
            "{refused:?}"
        );
        assert!(refused.message().contains(says), "{}", refused.message());
    }
    let here = gates("kopia-server:https://kopia:51515", serde_json::json!({}));
    assert_eq!(here.map(|refs| refs.len()), Ok(1));
}
