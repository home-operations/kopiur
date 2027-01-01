//! What a `fromPolicy` restore does when the kopia server shows no snapshot: up to the
//! mover's work, for every place that decides it.

use serde_json::{Value, json};

use super::*;
use crate::test_fixtures::{policy, recording_context};

fn context(backend: Value) -> crate::context::Context {
    let mut spec = json!({ "backend": backend });
    if spec["backend"]["kopiaServer"].is_null() {
        spec["encryption"] = json!({ "passwordSecretRef": { "name": "pw" } });
    }
    let policy = policy("pg", json!([{ "pvc": { "name": "data" } }]));
    recording_context(vec![
        ("snapshotpolicies", serde_json::to_value(policy).unwrap()),
        (
            "repositories",
            json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
                    "metadata": { "name": "nas", "namespace": "billing", "uid": "uid-nas" },
                    "spec": spec, "status": { "phase": "Ready" } }),
        ),
    ])
    .0
}

/// The selector the mover gets.
async fn selector(ctx: &crate::context::Context, on_missing: Option<&str>) -> RestoreSelector {
    let mut spec = json!({ "source": { "fromPolicy": { "name": "pg", "sourcePath": "/pvc/data" } },
                           "target": { "pvcRef": { "name": "data" } } });
    if let Some(on_missing) = on_missing {
        spec["policy"] = json!({ "onMissingSnapshot": on_missing });
    }
    let mut restore = Restore::new("r", serde_json::from_value(spec).unwrap());
    restore.metadata.namespace = Some("billing".into());
    let mut cache = PassCache::default();
    let resolved = resolve_snapshot(ctx, &restore, "billing", 0, None, &mut cache)
        .await
        .unwrap();
    match resolved {
        SourceResolution::Resolved(Some(ResolveOutcome::Deferred(selector))) => selector,
        _ => panic!("fromPolicy leaves the choice to the mover"),
    }
}

/// A server leaves out what the login may not see. An empty volume that says `Completed`
/// would hide that, so nobody gets one without having asked.
#[tokio::test]
async fn an_empty_volume_over_a_hidden_snapshot_needs_an_explicit_continue() {
    let server = context(json!({ "kopiaServer": {
        "url": "https://kopia:51515",
        "login": { "username": "kopiur", "hostname": "cluster-a",
                   "passwordSecretRef": { "name": "login" } } } }));
    let direct = context(json!({ "s3": { "bucket": "b" } }));
    for (what, ctx, setting, want) in [
        ("server", &server, None, OnMissingSnapshot::Fail),
        (
            "server",
            &server,
            Some("Continue"),
            OnMissingSnapshot::Continue,
        ),
        ("server", &server, Some("Fail"), OnMissingSnapshot::Fail),
        ("direct", &direct, None, OnMissingSnapshot::Continue),
        ("direct", &direct, Some("Fail"), OnMissingSnapshot::Fail),
    ] {
        assert_eq!(
            selector(ctx, setting).await.on_missing,
            want,
            "{what} {setting:?}"
        );
    }
}
