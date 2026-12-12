use super::*;

/// The policy read must FAIL the fire rather than degrade to a destructive
/// default (#238 review): a `None` from a failed read reaches the webhook,
/// which stamps `Delete` over the recipe's `Retain`/`Orphan` intent.
mod policy_read_propagates_errors {
    use super::*;
    use http::{Request, Response, StatusCode};
    use kube::Client;
    use kube::client::Body;

    fn mock_client(status: StatusCode, body: serde_json::Value) -> Client {
        let body = Arc::new(body);
        let svc = tower::service_fn(move |_req: Request<Body>| {
            let body = body.clone();
            async move {
                let resp = Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&*body).unwrap()))
                    .unwrap();
                Ok::<_, std::convert::Infallible>(resp)
            }
        });
        Client::new(svc, "default")
    }

    fn status_body(code: u16, reason: &str) -> serde_json::Value {
        serde_json::json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure",
            "reason": reason, "code": code,
        })
    }

    fn pref() -> PolicyRef {
        PolicyRef {
            name: "test-pvc".into(),
            namespace: None,
        }
    }

    #[tokio::test]
    async fn transient_read_failure_errors_instead_of_defaulting() {
        // A 5xx must propagate so the fire is skipped/retried — never fire with
        // a wrong (Delete) default over a Retain/Orphan intent.
        let client = mock_client(
            StatusCode::INTERNAL_SERVER_ERROR,
            status_body(500, "InternalError"),
        );
        let ctx = Context::test_context(client);
        let r = policy_default_deletion_policy(&ctx, &pref(), "default").await;
        assert!(
            r.is_err(),
            "a failing policy read must propagate, got {r:?}"
        );
    }

    #[tokio::test]
    async fn missing_policy_is_missing_dependency() {
        // A genuinely-absent policy is an error too (mirrors the timezone
        // resolver) — the fire has nothing to inherit from, so skip/retry.
        let client = mock_client(StatusCode::NOT_FOUND, status_body(404, "NotFound"));
        let ctx = Context::test_context(client);
        let r = policy_default_deletion_policy(&ctx, &pref(), "default").await;
        assert!(
            matches!(r, Err(Error::MissingDependency(_))),
            "a missing policy must be MissingDependency, got {r:?}"
        );
    }

    #[tokio::test]
    async fn terminating_policy_is_missing_dependency() {
        // A policy mid-deletion must be treated EXACTLY like an absent one —
        // never fire a Snapshot into a recipe whose own deletion cascade may
        // already have LISTed (and so will never account for) this child.
        let body = serde_json::json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "SnapshotPolicy",
            "metadata": {
                "name": "test-pvc",
                "namespace": "default",
                "deletionTimestamp": "2024-01-01T00:00:00Z",
            },
            "spec": { "repository": { "name": "repo" } },
        });
        let client = mock_client(StatusCode::OK, body);
        let ctx = Context::test_context(client);
        let r = policy_default_deletion_policy(&ctx, &pref(), "default").await;
        assert!(
            matches!(r, Err(Error::MissingDependency(_))),
            "a terminating policy must be MissingDependency, got {r:?}"
        );
    }
}

/// A minimal `SnapshotPolicy` fixture with an optional deletionTimestamp,
/// for [`policy_usable`].
fn policy_fixture(terminating: bool) -> SnapshotPolicy {
    let mut p = SnapshotPolicy::new(
        "pg",
        kopiur_api::SnapshotPolicySpec {
            repository: Some(kopiur_api::common::RepositoryRef {
                kind: Default::default(),
                name: "repo".into(),
                namespace: None,
            }),
            repositories: vec![],
            identity: None,
            sources: vec![],
            copy_method: Default::default(),
            volume_snapshot_class_name: None,
            staging: None,
            group_by: None,
            retention: None,
            default_deletion_policy: None,
            compression: None,
            files: None,
            extra_args: vec![],
            kopia_args: None,
            error_handling: None,
            upload: None,
            verification: None,
            preflight: None,
            suspend: false,
            hooks: None,
            mover: None,
            credential_projection: None,
            deletion: None,
            adoption: None,
            readiness: None,
            trigger: None,
        },
    );
    if terminating {
        p.metadata.deletion_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    }
    p
}

#[test]
fn policy_usable_true_when_live_false_when_terminating() {
    assert!(policy_usable(&policy_fixture(false)));
    assert!(!policy_usable(&policy_fixture(true)));
}

/// A minimal labeled policy in a namespace, for [`select_policy_targets`]
/// (parsed the cluster's way: JSON value → typed).
fn selectable_policy(ns: &str, name: &str, tier: Option<&str>, suspend: bool) -> SnapshotPolicy {
    let mut labels = serde_json::Map::new();
    if let Some(t) = tier {
        labels.insert("tier".to_string(), serde_json::Value::String(t.into()));
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": ns, "labels": labels },
        "spec": { "repository": { "name": "repo" }, "suspend": suspend },
    }))
    .expect("valid SnapshotPolicy fixture")
}

// --- select_policy_targets: the in-process replacement for the namespaced
// selector LIST (#382 M2). The namespace filter INSIDE the kernel is the
// audit-C4 guard: the reflector store is install-scope-wide, so a
// label-only filter would merge another namespace's same-labeled policy
// into this schedule's fan-out. ---
#[test]
fn select_policy_targets_filters_namespace_label_and_suspend() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
    let selector = LabelSelector {
        match_labels: Some(BTreeMap::from([(
            "tier".to_string(),
            "critical".to_string(),
        )])),
        ..Default::default()
    };
    let policies = [
        selectable_policy("team-a", "zz-match", Some("critical"), false),
        selectable_policy("team-a", "aa-match", Some("critical"), false),
        // C4: same labels, OTHER namespace — must be excluded.
        selectable_policy("team-b", "intruder", Some("critical"), false),
        // §14(e): suspended — must be excluded even when matching.
        selectable_policy("team-a", "paused", Some("critical"), true),
        // Label mismatch / unlabeled — excluded by the selector.
        selectable_policy("team-a", "wrong-tier", Some("low"), false),
        selectable_policy("team-a", "unlabeled", None, false),
    ];
    let refs = select_policy_targets(policies.iter(), "team-a", &selector);
    let names: Vec<_> = refs.iter().map(|r| r.name.as_str()).collect();
    // Sorted by name (parity with the apiserver's name-ordered LIST).
    assert_eq!(names, vec!["aa-match", "zz-match"]);
    assert!(
        refs.iter().all(|r| r.namespace.is_none()),
        "selector targets are namespace-local by design"
    );
    // An empty selector still honors namespace + suspend.
    let all = select_policy_targets(policies.iter(), "team-a", &LabelSelector::default());
    let all_names: Vec<_> = all.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        all_names,
        vec!["aa-match", "unlabeled", "wrong-tier", "zz-match"]
    );
}

// --- fire_policy_not_found: the store-miss → live-confirmed-404 mapping
// must keep the EXACT error shape a bare `Api::get` raised (#382 M2), so
// classification (Transient via Error::Kube) and messages are unchanged. ---
#[test]
fn fire_policy_not_found_matches_bare_get_404_shape() {
    let err = fire_policy_not_found("pg");
    match err {
        Error::Kube(kube::Error::Api(status)) => {
            assert_eq!(status.code, 404);
            assert_eq!(status.reason, "NotFound");
            assert_eq!(
                status.message,
                "snapshotpolicies.kopiur.home-operations.com \"pg\" not found"
            );
        }
        other => panic!("must be the kube Api 404 shape, got {other:?}"),
    }
}
