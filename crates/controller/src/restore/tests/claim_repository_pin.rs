//! A populator claim's pin names the repository its source resolved to, as a
//! direct restore's does.

use super::*;

use http::StatusCode;

/// Resolve one claim of a populator restoring `Snapshot` `source_ns/b`, which
/// is in the repository `nas` of its own namespace; returns the claim's pin.
async fn claim_pin(source_ns: &'static str) -> ResolvedRestore {
    let restore: Restore = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "app", "namespace": "media", "uid": "uid-r" },
        "spec": {
            "source": { "snapshotRef": { "name": "b", "namespace": source_ns } },
            "target": { "populator": {} },
        },
    }))
    .expect("a Restore decodes the cluster's way");
    let client = kopiur_testkit::routed_client("media", move |req| {
        if req
            .path
            .ends_with(&format!("/namespaces/{source_ns}/snapshots/b"))
        {
            (
                StatusCode::OK,
                serde_json::json!({
                    "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot",
                    "metadata": { "name": "b", "namespace": source_ns },
                    "spec": { "repository": { "name": "nas" } },
                    "status": { "snapshot": {
                        "kopiaSnapshotID": "k123",
                        "identity": { "username": "app", "hostname": "media" },
                    } },
                }),
            )
        } else {
            (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body())
        }
    });
    let ctx = Context::test_context(client);
    let consumer = Default::default();
    let cc = ClaimContext {
        consumer: &consumer,
        consumer_name: "data".into(),
        uid: "uid-c".into(),
        prime_name: "prime-uid-c".into(),
        job_name: "populate".into(),
        job_reuse: JobNameReuse::Fresh,
        prev: None,
    };
    let (mut pin, mut path) = (None, None);
    let resolution = resolve_claim_source(
        &ctx,
        &restore,
        "media",
        &cc,
        &mut PassCache::default(),
        &mut pin,
        &mut path,
    )
    .await
    .expect("the source resolves");
    assert!(matches!(resolution, ClaimResolution::Restore(_)));
    pin.expect("the claim is pinned")
}

/// The Snapshot's reference names no namespace, which means the SNAPSHOT's: the
/// pin spells it out, so it reads the same from the Restore's namespace.
#[tokio::test]
async fn a_claims_pin_names_the_repository_with_its_namespace() {
    for source_ns in ["media", "infra"] {
        let pin = claim_pin(source_ns).await;
        assert_eq!(pin.kopia_snapshot_id.as_deref(), Some("k123"));
        let repository = pin.repository.expect("the pin names its repository");
        assert_eq!(repository.name, "nas");
        assert_eq!(repository.namespace.as_deref(), Some(source_ns));
    }
}
