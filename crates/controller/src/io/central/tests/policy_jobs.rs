use super::*;

#[test]
fn a_repo_only_job_runs_centrally_only_for_a_central_cluster_repository() {
    use kopiur_api::common::RepositoryKind;
    let central = RepoJobSite::Central {
        namespace: "kopiur-system".into(),
    };
    assert_eq!(
        RepoJobSite::of(
            RepositoryKind::ClusterRepository,
            ExecutionMode::Central,
            Some("kopiur-system"),
            false
        ),
        Ok(central.clone())
    );
    assert_eq!(central.namespace("billing"), "kopiur-system");
    assert!(central.is_central());

    // Every other combination stays beside its owner.
    for (kind, mode) in [
        (
            RepositoryKind::ClusterRepository,
            ExecutionMode::InNamespace,
        ),
        (RepositoryKind::Repository, ExecutionMode::InNamespace),
        // A namespaced Repository has no `execution` field; a `Central`
        // here could only be a caller's mistake, and must not move the Job.
        (RepositoryKind::Repository, ExecutionMode::Central),
    ] {
        let site = RepoJobSite::of(kind, mode, Some("kopiur-system"), false).unwrap();
        assert_eq!(site, RepoJobSite::InNamespace, "{kind:?} {mode:?}");
        assert_eq!(site.namespace("billing"), "billing");
    }

    // A Central repository on an install that cannot run movers centrally
    // is an error, never a quiet fall back to the workload namespace.
    let (reason, message) = RepoJobSite::of(
        RepositoryKind::ClusterRepository,
        ExecutionMode::Central,
        Some("kopiur-system"),
        true,
    )
    .unwrap_err();
    assert_eq!(reason, REASON_CENTRAL_UNAVAILABLE);
    assert!(message.contains("namespaced install"), "{message}");
    let (reason, message) = RepoJobSite::of(
        RepositoryKind::ClusterRepository,
        ExecutionMode::Central,
        None,
        false,
    )
    .unwrap_err();
    assert_eq!(reason, REASON_CENTRAL_UNAVAILABLE);
    assert!(message.contains("KOPIUR_NAMESPACE"), "{message}");
    // The shared message carries no trailing period: callers append theirs.
    assert!(!message.ends_with('.'), "{message}");
}

#[test]
fn a_central_policy_job_is_foreign_to_every_owner_but_its_policy() {
    let central = RepoJobSite::Central {
        namespace: "kopiur-system".into(),
    };
    let mut marked = ObjectMeta {
        owner_references: Some(vec![owner("uid-1")]),
        ..Default::default()
    };
    mark_central_policy(&mut marked, "billing", "postgres", "uid-1");
    assert_eq!(marked.owner_references, None);
    assert_eq!(
        marked
            .annotations
            .as_ref()
            .and_then(|a| a.get(CENTRAL_POLICY_ANNOTATION))
            .map(String::as_str),
        Some("billing/postgres")
    );
    let plain = ObjectMeta::default();

    // Its own policy.
    assert!(!central.is_foreign(&marked, is_policys(&marked, "uid-1")));
    // A same-named policy from another namespace, and an in-namespace
    // policy of the operator namespace: neither may count or use it.
    assert!(central.is_foreign(&marked, is_policys(&marked, "uid-2")));
    assert!(RepoJobSite::InNamespace.is_foreign(&marked, is_policys(&marked, "uid-1")));
    // An unmarked Job is an in-namespace owner's, never a central owner's.
    assert!(!RepoJobSite::InNamespace.is_foreign(&plain, false));
    assert!(central.is_foreign(&plain, false));
    // A central backup's or restore's object is not an in-namespace Job either.
    assert!(has_central_mark(&marked));
}

/// The policy's finalizer is the only thing that deletes its central cache
/// claims. It must select them by the policy's UID, and delete exactly the
/// claim it listed: a claim re-created under that name is left alone.
#[tokio::test]
async fn reaping_a_policys_cache_claims_selects_by_uid_and_deletes_exactly_those() {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;
    use std::sync::{Arc, Mutex};

    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let svc = {
        let log = log.clone();
        tower::service_fn(move |req: Request<Body>| {
            let log = log.clone();
            async move {
                let method = req.method().as_str().to_string();
                let uri = req.uri().to_string();
                let bytes = http_body_util::BodyExt::collect(req.into_body())
                    .await
                    .expect("collect request body")
                    .to_bytes();
                log.lock().unwrap().push(format!(
                    "{method} {uri} {}",
                    String::from_utf8_lossy(&bytes)
                ));
                let json = match method.as_str() {
                    "GET" => serde_json::json!({
                        "apiVersion": "v1", "kind": "PersistentVolumeClaimList",
                        "metadata": {},
                        "items": [
                            { "metadata": { "name": "kopiur-cache-a", "uid": "pvc-a" } },
                            { "metadata": { "name": "kopiur-cache-b", "uid": "pvc-b" } },
                        ],
                    }),
                    _ => serde_json::json!({
                        "apiVersion": "v1", "kind": "PersistentVolumeClaim",
                        "metadata": { "name": "deleted" },
                    }),
                };
                Ok::<_, std::convert::Infallible>(
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(Body::from(serde_json::to_vec(&json).unwrap()))
                        .unwrap(),
                )
            }
        })
    };
    let client = kube::Client::new(svc, "kopiur-system");
    reap_central_policy_cache_pvcs(&client, "kopiur-system", "uid-pg")
        .await
        .expect("reap");

    let log = log.lock().unwrap().clone();
    assert!(
        log[0].starts_with("GET /api/v1/namespaces/kopiur-system/persistentvolumeclaims?")
            && log[0].contains("labelSelector=kopiur.home-operations.com%2Fpolicy-uid%3Duid-pg"),
        "the claims are listed by the policy's UID label: {}",
        log[0]
    );
    let deletes: Vec<&String> = log.iter().filter(|l| l.starts_with("DELETE")).collect();
    assert_eq!(deletes.len(), 2, "{log:?}");
    for (delete, (name, uid)) in deletes
        .iter()
        .zip([("kopiur-cache-a", "pvc-a"), ("kopiur-cache-b", "pvc-b")])
    {
        assert!(
            delete.contains(&format!("/persistentvolumeclaims/{name}")),
            "{delete}"
        );
        assert!(
            delete.contains(&format!(r#""preconditions":{{"uid":"{uid}"}}"#)),
            "the delete is pinned to the listed claim's UID: {delete}"
        );
    }
}

#[test]
fn marking_central_drops_the_owner_reference() {
    let mut meta = ObjectMeta {
        owner_references: Some(vec![owner("uid-1")]),
        ..Default::default()
    };
    mark_central(&mut meta, "billing", "nightly", "uid-1");
    assert_eq!(meta.owner_references, None);
    assert!(is_ours(&meta, "uid-1"));
    assert!(!is_ours(&ObjectMeta::default(), "uid-1"));
}
