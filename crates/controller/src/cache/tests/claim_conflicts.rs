use super::*;

// --- #760: a claim that belongs to someone else ------------------------------

#[test]
fn a_cache_claim_conflict_says_what_why_and_the_fix() {
    let note = cache_pvc_conflict_note("kopiur-system/kopiur-cache-pg-94c57734fbfe76da");
    assert!(
        note.contains("`kopiur-system/kopiur-cache-pg-94c57734fbfe76da`"),
        "names the PVC with its namespace: {note}"
    );
    assert!(note.contains("belongs to a different owner"), "{note}");
    assert!(note.contains("Backups continue"), "{note}");
    assert!(note.contains("Fix:"), "carries the fix: {note}");
    assert!(note.len() <= 1024, "Event note limit: {}", note.len());
}

/// A cache is an optimization. A claim under the policy's claim name that
/// belongs to someone else must not be mounted, and must not stop the backup
/// either: the run gets a fresh volume of the configured size and class.
#[tokio::test]
async fn a_foreign_cache_claim_degrades_the_run_to_a_fresh_volume() {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;

    // Every claim GET answers an unmarked claim; everything else (the Event
    // POST included) is a 404, which the best-effort publisher swallows.
    let svc = tower::service_fn(move |req: Request<Body>| async move {
        let claim = req.method() == "GET" && req.uri().path().contains("/persistentvolumeclaims/");
        let (status, json) = if claim {
            (
                StatusCode::OK,
                serde_json::json!({
                    "apiVersion": "v1", "kind": "PersistentVolumeClaim",
                    "metadata": { "name": "kopiur-cache-pg", "namespace": "kopiur-system" },
                    "spec": { "resources": { "requests": { "storage": "1Gi" } } },
                }),
            )
        } else {
            (
                StatusCode::NOT_FOUND,
                serde_json::json!({
                    "kind": "Status", "apiVersion": "v1", "status": "Failure", "code": 404,
                }),
            )
        };
        Ok::<_, std::convert::Infallible>(
            Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&json).unwrap()))
                .unwrap(),
        )
    });
    let ctx = crate::context::Context::test_context(kube::Client::new(svc, "kopiur-system"));
    let eff = CacheDefaults {
        capacity: Some("2Gi".into()),
        storage_class_name: Some("fast".into()),
        mode: Some(CacheVolumeMode::Persistent),
        ..Default::default()
    };
    let resolved = resolve_cache_volume(
        &ctx,
        "kopiur-system",
        CachePvcOwner::Central {
            kind: crate::io::CentralCacheOwnerKind::SnapshotPolicy {
                repository: "shared".into(),
                source_pvc: None,
            },
            namespace: "billing".into(),
            name: "pg".into(),
            uid: "uid-pg".into(),
        },
        "kopiur-cache-pg",
        Some(&eff),
    )
    .await
    .expect("a foreign claim must not fail the run");
    assert_eq!(
        resolved.volume,
        CacheVolume::Ephemeral {
            capacity: "2Gi".into(),
            storage_class: Some("fast".into()),
        }
    );
    assert_eq!(resolved.capacity.as_deref(), Some("2Gi"));
    assert_eq!(resolved.configured.as_deref(), Some("2Gi"));
}
