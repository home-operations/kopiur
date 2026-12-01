use super::*;

/// A `Maintenance` CREATE claiming `ClusterRepository/shared` (uid
/// `uid-1`) as its controller owner, carrying a cache whose budgets the
/// legacy bound refuses unless the owner verifiably vouches for it (#714).
fn projected_maintenance_request() -> AdmissionRequest<DynamicObject> {
    let mut req = admission_request(
        "Maintenance",
        json!({
            "repository": { "kind": "ClusterRepository", "name": "shared" },
            "ownership": { "owner": "kopiur/shared" },
            "schedule": {
                "quick": { "cron": "0 */6 * * *" },
                "full": { "cron": "0 3 * * 0" },
            },
            "mover": { "cache": { "capacity": "2Gi", "contentCacheSizeMb": 5000 } },
        }),
    );
    let owner = serde_json::from_value(json!([{
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "name": "shared",
        "uid": "uid-1",
        "controller": true,
    }]))
    .expect("owner refs decode");
    req.object
        .as_mut()
        .expect("object")
        .metadata
        .owner_references = Some(owner);
    req
}

/// A `Client` answering every GET with `ClusterRepository/shared` (uid
/// `uid-1`) whose `spec.maintenance.mover.cache` matches the request's.
fn owner_repo_client() -> Client {
    let body = json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "ClusterRepository",
        "metadata": { "name": "shared", "uid": "uid-1" },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": {
                "passwordSecretRef": { "name": "pw", "namespace": "kopiur-system" },
            },
            "allowedNamespaces": { "all": true },
            "maintenance": {
                "mover": { "cache": { "capacity": "2Gi", "contentCacheSizeMb": 5000 } },
            },
        },
    });
    let svc = tower::service_fn(move |_req: http::Request<kube::client::Body>| {
        let body = body.clone();
        async move {
            let resp = http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(kube::client::Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap();
            Ok::<_, std::convert::Infallible>(resp)
        }
    });
    Client::new(svc, "test-ns")
}

/// #714's exemption still applies through `referent::fetch` when the
/// owner is verifiably Found with a matching uid and cache.
#[tokio::test]
async fn a_verified_owner_still_exempts_the_projected_maintenance() {
    let client = owner_repo_client();
    let resp = dispatch(&projected_maintenance_request(), Some(&client)).await;
    assert!(resp.allowed, "{}", resp.result.message);
}

/// The exemption has the OPPOSITE polarity to a reference check: an
/// owner that does not exist (404) grants nothing, so the legacy bound
/// applies and the object is refused.
#[tokio::test]
async fn a_not_found_owner_grants_no_legacy_cache_exemption() {
    let client = not_found_client();
    let resp = dispatch(&projected_maintenance_request(), Some(&client)).await;
    assert!(
        !resp.allowed,
        "a missing owner must not vouch for the cache"
    );
}

/// ...and neither does an owner that cannot be read (403).
#[tokio::test]
async fn an_unreadable_owner_grants_no_legacy_cache_exemption() {
    let client = status_client(403, "Forbidden");
    let resp = dispatch(&projected_maintenance_request(), Some(&client)).await;
    assert!(
        !resp.allowed,
        "an unreadable owner must not vouch for the cache"
    );
}
