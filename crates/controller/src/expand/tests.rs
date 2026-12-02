use super::*;

use http::{Request, Response};
use kube::client::Body;

fn selector_policy(match_names: &[&str]) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "nightly", "namespace": "media" },
        "spec": {
            "repository": { "kind": "Repository", "name": "nas" },
            "sources": [ { "pvcSelector": {
                "namespaceSelector": { "matchNames": match_names },
            } } ],
        }
    }))
    .expect("selector policy fixture")
}

/// A client that answers every PVC list with `items` and fails the test on
/// anything else.
fn pvc_list_client(items: serde_json::Value) -> kube::Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let items = items.clone();
        async move {
            assert_eq!(
                req.uri().path(),
                "/api/v1/namespaces/media/persistentvolumeclaims",
                "only the policy's own namespace is ever listed"
            );
            let body = serde_json::json!({
                "kind": "PersistentVolumeClaimList", "apiVersion": "v1",
                "metadata": {}, "items": items,
            });
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(200)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
        }
    });
    kube::Client::new(svc, "media")
}

fn pvc(name: &str) -> serde_json::Value {
    serde_json::json!({ "metadata": { "name": name, "namespace": "media" } })
}

#[tokio::test]
async fn match_pvcs_refuses_a_foreign_namespace_with_the_shared_rule() {
    let policy = selector_policy(&["other"]);
    let client = pvc_list_client(serde_json::json!([]));
    let err = match_pvcs(&client, &policy).await.expect_err("foreign ns");
    let Error::Validation(msg) = &err else {
        panic!("expected Error::Validation, got {err:?}");
    };
    let rule = pvc_selector_namespaces(
        "media",
        policy.spec.sources[0].pvc_selector.as_ref().unwrap(),
    )
    .unwrap_err();
    assert_eq!(msg, &format!("SnapshotPolicy `nightly`: {rule}"));
    assert!(
        msg.contains("Fix: use one SnapshotPolicy per namespace"),
        "{msg}"
    );
}

#[tokio::test]
async fn match_pvcs_tolerates_own_namespace_and_sorts_its_matches() {
    let policy = selector_policy(&["media"]);
    let client = pvc_list_client(serde_json::json!([pvc("b"), pvc("a"), pvc("b")]));
    let got = match_pvcs(&client, &policy)
        .await
        .expect("own ns is tolerated");
    let names: Vec<&str> = got[&0].iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
}
