//! `storageStats.snapshotCount` is written by the catalog scan ONLY, for both
//! kinds (arbiter verdict CTL-C-1), plus golden pins of the finalize success
//! body per kind.

use serde_json::{Value, json};

use kopiur_api::backend::{Backend, FilesystemBackend};
use kopiur_mover::bootstrap::BootstrapResult;

use crate::repository::bootstrap::finalize::success_patch;
use crate::repository::catalog_scan::scan_status_patch;
use crate::repository::shared::RepoObject;
use crate::repository::tests::fixtures;

const NOW: &str = "2026-12-01T00:00:00+00:00";
const OBSERVED_AT: &str = "2026-11-30T23:59:00+00:00";

fn backend() -> Backend {
    Backend::Filesystem(FilesystemBackend {
        path: "/repo".into(),
        volume: None,
    })
}

/// A successful result that DID list (snapshot_count present) and counted
/// index blobs.
fn listed_result(index_blobs: Option<i64>) -> BootstrapResult {
    let mut raw = json!({ "success": true, "uniqueId": "U1", "snapshotCount": 42 });
    if let Some(n) = index_blobs {
        raw["indexBlobCount"] = json!(n);
    }
    serde_json::from_value(raw).expect("a bootstrap result")
}

fn finalize_patch<R: RepoObject>(repo: &R, index_blobs: Option<i64>) -> Value {
    success_patch(
        repo,
        &repo.any().route().expect("direct storage"),
        &backend(),
        &listed_result(index_blobs),
        Some("rv-7"),
        OBSERVED_AT,
        false,
        NOW,
    )
    .status_patch
}

fn assert_no_snapshot_count<R: RepoObject>(repo: &R, kind: &str) {
    // With an index-blob observation: storageStats carries that, and only that.
    let patch = finalize_patch(repo, Some(10));
    let stats = patch["storageStats"]
        .as_object()
        .unwrap_or_else(|| panic!("{kind}: storageStats present: {patch}"));
    assert_eq!(stats.get("indexBlobCount"), Some(&json!(10)), "{kind}");
    assert!(
        !stats.contains_key("snapshotCount"),
        "{kind}: finalize must not stamp snapshotCount outside a scan: {patch}"
    );
    // Without one: no storageStats at all (never an empty or count-only object).
    let patch = finalize_patch(repo, None);
    assert!(patch.get("storageStats").is_none(), "{kind}: {patch}");
}

#[test]
fn finalize_storage_stats_snapshot_count_policy() {
    // Scan NOT due → the finalize body is all that is written: no snapshotCount,
    // for either kind (the ClusterRepository used to stamp the raw listing count).
    assert_no_snapshot_count(&fixtures::namespaced(json!({}), json!({})), "Repository");
    assert_no_snapshot_count(
        &fixtures::cluster(json!({}), json!({})),
        "ClusterRepository",
    );

    // Scan due → the scan's body carries snapshotCount = the listing's total,
    // paired with the totalSizeBytes of the same observation. One builder for
    // both kinds.
    let patch = scan_status_patch(5, 1, &json!("Complete"), 42, 4096, Some("tok"), NOW);
    assert_eq!(patch["storageStats"]["snapshotCount"], json!(42));
    assert_eq!(patch["storageStats"]["totalSizeBytes"], json!(4096));
    assert_eq!(patch["catalog"]["scanRequestHonored"], json!("tok"));
    assert_eq!(patch["catalog"]["lastRefreshAt"], json!(NOW));
}

/// Golden pins of the finalize success body per kind: identical lifecycle
/// fields, plus the cluster-only `allowedNamespaceCount` scope field.
#[test]
fn golden_finalize_success_body_per_kind() {
    let common = |extra: Value| {
        let mut body = json!({
            "phase": "Ready",
            "backend": "Filesystem",
            "uniqueId": "U1",
            "observedGeneration": 3,
            "resolvedCredentialVersion": "rv-7",
            "storageStats": { "indexBlobCount": 10, "indexBlobCountAt": OBSERVED_AT },
        });
        if let (Some(b), Value::Object(e)) = (body.as_object_mut(), extra) {
            b.extend(e);
        }
        body
    };
    let strip = |mut v: Value| {
        // Conditions/health carry their own pins; the scope fields are the point.
        let o = v.as_object_mut().expect("object");
        o.remove("health");
        v
    };
    assert_eq!(
        strip(finalize_patch(
            &fixtures::namespaced(json!({}), json!({})),
            Some(10)
        )),
        common(json!({}))
    );
    assert_eq!(
        strip(finalize_patch(
            &fixtures::cluster(json!({}), json!({})),
            Some(10)
        )),
        common(json!({ "allowedNamespaceCount": 2 }))
    );
}
