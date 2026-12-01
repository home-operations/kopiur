use super::*;

fn policy(v: serde_json::Value) -> SnapshotPolicy {
    serde_json::from_value(v).expect("policy fixture decodes")
}

#[test]
fn expand_per_source_covers_every_resolved_path() {
    let p = policy(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "billing" },
        "spec": {
            "repository": { "kind": "Repository", "name": "dst" },
            "sources": [ { "pvcSelector": { "labelSelector": { "matchLabels": { "app": "pg" } } } } ]
        },
        "status": { "resolved": {
            "identity": { "username": "pg", "hostname": "billing" },
            "sources": [
                { "pvc": "billing/data-0", "sourcePath": "/pvc/data-0" },
                { "pvc": "billing/data-1", "sourcePath": "/pvc/data-1" },
            ]
        } }
    }));
    let base = pinned_identity(&p, "Repository/billing/dst", "billing").expect("pinned identity");
    let ids = expand_per_source(&p, base);
    let paths: Vec<Option<&str>> = ids.iter().map(|i| i.source_path.as_deref()).collect();
    assert_eq!(paths, vec![Some("/pvc/data-0"), Some("/pvc/data-1")]);
    assert!(
        ids.iter()
            .all(|i| i.username == "pg" && i.hostname == "billing")
    );
}

#[test]
fn pinned_identity_prefers_the_destinations_per_repo_entry() {
    // A multi-repo policy pins per-repo identities; its top-level
    // resolved.identity is None. The destination's OWN entry must win —
    // the other member's identity may differ under different
    // identityDefaults.
    let p = policy(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "billing" },
        "spec": {
            "repositories": [
                { "kind": "Repository", "name": "other" },
                { "kind": "Repository", "name": "dst" },
            ],
            "sources": [ { "pvc": { "name": "data" } } ]
        },
        "status": { "resolved": { "repositories": [
            {
                "repository": { "kind": "Repository", "name": "other" },
                "identity": { "username": "pg", "hostname": "elsewhere" },
            },
            {
                "repository": { "kind": "Repository", "name": "dst" },
                "identity": { "username": "pg", "hostname": "billing.dest" },
            },
        ] } }
    }));
    let id = pinned_identity(&p, "Repository/billing/dst", "billing").expect("dest entry");
    assert_eq!(id.hostname, "billing.dest");
    // No entry for the destination (and no top-level identity) → None, so
    // the caller falls back to live resolution under the destination's
    // identityDefaults.
    assert_eq!(
        pinned_identity(&p, "Repository/billing/absent", "billing"),
        None
    );
}

#[test]
fn expand_per_source_falls_back_to_the_base_identity() {
    let p = policy(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "billing" },
        "spec": {
            "repository": { "kind": "Repository", "name": "dst" },
            "sources": [ { "pvc": { "name": "data" } } ]
        }
    }));
    let base = ResolvedIdentity {
        username: "pg".into(),
        hostname: "billing".into(),
        source_path: Some("/pvc/data".into()),
    };
    let ids = expand_per_source(&p, base.clone());
    assert_eq!(ids, vec![base]);
}
