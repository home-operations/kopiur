use super::*;
use http::Method;

fn expect(verb: KubeVerb, group: &str, kind: &str) -> RequestLabels {
    RequestLabels {
        verb,
        group: group.to_string(),
        kind: kind.to_string(),
    }
}

#[test]
fn classify_core_group_object_and_collection() {
    // Single object → get.
    assert_eq!(
        classify_kube_request(&Method::GET, "/api/v1/namespaces/x/secrets/y", None),
        expect(KubeVerb::Get, "", "secrets"),
    );
    // Collection → list.
    assert_eq!(
        classify_kube_request(&Method::GET, "/api/v1/namespaces/x/secrets", None),
        expect(KubeVerb::List, "", "secrets"),
    );
    // Core cluster-scoped collection (PVs).
    assert_eq!(
        classify_kube_request(&Method::GET, "/api/v1/persistentvolumes", None),
        expect(KubeVerb::List, "", "persistentvolumes"),
    );
}

#[test]
fn classify_named_group_paths() {
    // Namespaced CRD collection.
    assert_eq!(
        classify_kube_request(
            &Method::GET,
            "/apis/kopiur.home-operations.com/v1alpha1/namespaces/x/snapshots",
            None,
        ),
        expect(KubeVerb::List, "kopiur.home-operations.com", "snapshots"),
    );
    // Namespaced named group object (the election Lease).
    assert_eq!(
        classify_kube_request(
            &Method::PUT,
            "/apis/coordination.k8s.io/v1/namespaces/kopiur-system/leases/kopiur",
            None,
        ),
        expect(KubeVerb::Update, "coordination.k8s.io", "leases"),
    );
}

#[test]
fn classify_cluster_scoped_and_namespace_objects() {
    // Cluster-scoped CRD object.
    assert_eq!(
        classify_kube_request(
            &Method::GET,
            "/apis/kopiur.home-operations.com/v1alpha1/clusterrepositories/nas",
            None,
        ),
        expect(
            KubeVerb::Get,
            "kopiur.home-operations.com",
            "clusterrepositories"
        ),
    );
    // `namespaces` IS the resource when nothing follows the name:
    // GET /api/v1/namespaces/x is a get of the Namespace object, and
    // GET /api/v1/namespaces is a list of them (requestinfo parity).
    assert_eq!(
        classify_kube_request(&Method::GET, "/api/v1/namespaces/x", None),
        expect(KubeVerb::Get, "", "namespaces"),
    );
    assert_eq!(
        classify_kube_request(&Method::GET, "/api/v1/namespaces", None),
        expect(KubeVerb::List, "", "namespaces"),
    );
}

#[test]
fn classify_subresources_fold_into_kind() {
    assert_eq!(
        classify_kube_request(
            &Method::PATCH,
            "/apis/kopiur.home-operations.com/v1alpha1/namespaces/x/snapshots/y/status",
            None,
        ),
        expect(
            KubeVerb::Patch,
            "kopiur.home-operations.com",
            "snapshots/status"
        ),
    );
    // Core-group subresource (pod exec rides GET + upgrade).
    assert_eq!(
        classify_kube_request(&Method::GET, "/api/v1/namespaces/x/pods/y/exec", None),
        expect(KubeVerb::Get, "", "pods/exec"),
    );
}

#[test]
fn classify_watch_query_wins_over_path_shape() {
    assert_eq!(
        classify_kube_request(
            &Method::GET,
            "/apis/kopiur.home-operations.com/v1alpha1/namespaces/x/snapshots",
            Some("watch=true&resourceVersion=5&timeoutSeconds=290"),
        )
        .verb,
        KubeVerb::Watch,
    );
    // watch=false (or absent) keeps the path-shape verb.
    assert_eq!(
        classify_kube_request(
            &Method::GET,
            "/api/v1/namespaces/x/secrets",
            Some("watch=false&labelSelector=a%3Db"),
        )
        .verb,
        KubeVerb::List,
    );
    // watch=true on a non-GET method is not a watch.
    assert_eq!(
        classify_kube_request(
            &Method::DELETE,
            "/api/v1/namespaces/x/secrets/y",
            Some("watch=true")
        )
        .verb,
        KubeVerb::Delete,
    );
}

#[test]
fn classify_write_verbs_by_method_and_shape() {
    assert_eq!(
        classify_kube_request(&Method::POST, "/api/v1/namespaces/x/secrets", None).verb,
        KubeVerb::Create,
    );
    assert_eq!(
        classify_kube_request(&Method::DELETE, "/api/v1/namespaces/x/secrets/y", None).verb,
        KubeVerb::Delete,
    );
    assert_eq!(
        classify_kube_request(&Method::DELETE, "/api/v1/namespaces/x/secrets", None).verb,
        KubeVerb::DeleteCollection,
    );
    assert_eq!(
        classify_kube_request(&Method::HEAD, "/api/v1/namespaces/x/secrets", None).verb,
        KubeVerb::Other,
    );
}

#[test]
fn classify_unknown_paths_use_the_bounded_other_bucket() {
    for path in [
        "/version",
        "/api",
        "/apis",
        "/api/v1",
        "/openapi/v2",
        "/",
        "",
    ] {
        let got = classify_kube_request(&Method::GET, path, None);
        assert_eq!(
            got,
            expect(KubeVerb::Get, OTHER, OTHER),
            "path {path:?} must fold into the bounded other bucket",
        );
    }
    // Discovery of a named group's versions is 2/3 segments — still other.
    assert_eq!(
        classify_kube_request(&Method::GET, "/apis/kopiur.home-operations.com", None),
        expect(KubeVerb::Get, OTHER, OTHER),
    );
    assert_eq!(
        classify_kube_request(
            &Method::GET,
            "/apis/kopiur.home-operations.com/v1alpha1",
            None
        ),
        expect(KubeVerb::Get, OTHER, OTHER),
    );
}

#[test]
fn refine_patch_to_apply_only_on_apply_content_type() {
    assert_eq!(
        refine_patch_verb(KubeVerb::Patch, Some("application/apply-patch+yaml")),
        KubeVerb::Apply,
    );
    assert_eq!(
        refine_patch_verb(KubeVerb::Patch, Some("application/merge-patch+json")),
        KubeVerb::Patch,
    );
    assert_eq!(refine_patch_verb(KubeVerb::Patch, None), KubeVerb::Patch);
    // Only PATCH refines — a GET with a weird content type stays a get.
    assert_eq!(
        refine_patch_verb(KubeVerb::Get, Some("application/apply-patch+yaml")),
        KubeVerb::Get,
    );
}

/// The layer must add exactly one increment per request, carrying all four
/// labels, and stay fully transparent to the wrapped service.
#[tokio::test]
async fn layer_counts_each_request_once_with_all_labels() {
    let metrics = crate::metrics::Metrics::new();
    let layer = metrics.kube_client_layer("main");
    let svc = tower::service_fn(|_req: Request<Vec<u8>>| async move {
        Ok::<_, std::convert::Infallible>(http::Response::new(Vec::<u8>::new()))
    });
    let mut svc = layer.layer(svc);

    let get = Request::builder()
        .method(Method::GET)
        .uri("/apis/kopiur.home-operations.com/v1alpha1/namespaces/x/snapshots/y")
        .body(Vec::new())
        .unwrap();
    futures::future::poll_fn(|cx| Service::poll_ready(&mut svc, cx))
        .await
        .unwrap();
    svc.call(get).await.unwrap();

    // A server-side apply must land in the `apply` verb bucket.
    let apply = Request::builder()
        .method(Method::PATCH)
        .uri("/api/v1/namespaces/x/secrets/y")
        .header(http::header::CONTENT_TYPE, "application/apply-patch+yaml")
        .body(Vec::new())
        .unwrap();
    futures::future::poll_fn(|cx| Service::poll_ready(&mut svc, cx))
        .await
        .unwrap();
    svc.call(apply).await.unwrap();

    let text = String::from_utf8(metrics.gather()).unwrap();
    let get_line = text
        .lines()
        .find(|l| l.starts_with("kopiur_kube_client_requests_total{") && l.contains("verb=\"get\""))
        .unwrap_or_else(|| panic!("missing get series in exposition:\n{text}"));
    for label in [
        "verb=\"get\"",
        "group=\"kopiur.home-operations.com\"",
        "kind=\"snapshots\"",
        "client=\"main\"",
    ] {
        assert!(get_line.contains(label), "missing {label} in {get_line}");
    }
    assert!(
        get_line.trim_end().ends_with(" 1"),
        "exactly one increment expected: {get_line}"
    );

    let apply_line = text
        .lines()
        .find(|l| {
            l.starts_with("kopiur_kube_client_requests_total{") && l.contains("verb=\"apply\"")
        })
        .unwrap_or_else(|| panic!("missing apply series in exposition:\n{text}"));
    for label in ["group=\"\"", "kind=\"secrets\"", "client=\"main\""] {
        assert!(
            apply_line.contains(label),
            "missing {label} in {apply_line}"
        );
    }
}
