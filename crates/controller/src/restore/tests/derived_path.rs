//! What a hint about a derived path tells the user to type back in.

use serde_json::json;

use super::*;
use crate::test_fixtures::{direct_repo, policy, recording_context, server_repo};

/// Pasting the hinted path into `source.fromPolicy.sourcePath` must look at the same
/// place again.
#[test]
fn the_hinted_path_leads_back_to_the_recorded_one() {
    let policy = policy("pg", json!([{ "pvc": { "name": "data" } }]));
    let target = kopiur_api::snapshot::PvcTargetRef {
        namespace: "billing".into(),
        name: "data".into(),
    };
    for repo in [
        direct_repo(),
        server_repo("PerPolicy"),
        server_repo("Login"),
    ] {
        let lookup = |over: Option<&str>| {
            from_policy_lookup(&policy, "billing", &repo, over, Some(&target)).unwrap()
        };
        let recorded = lookup(None);
        let hinted =
            path_as_the_policy_names_it(&repo.route().unwrap(), recorded.path().unwrap()).unwrap();
        assert_eq!(hinted, "/pvc/data");
        assert_eq!(lookup(Some(&hinted)), recorded);
    }
    let login = server_repo("Login").route().unwrap();
    assert_eq!(path_as_the_policy_names_it(&login, "/etc"), None);
}

/// Direct storage still names every path, the namespaced form included.
#[tokio::test]
async fn a_direct_restores_hint_is_unchanged() {
    let restore: Restore = serde_json::from_value(json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Restore",
        "metadata": { "name": "r", "namespace": "billing" },
        "spec": { "source": { "fromPolicy": { "name": "pg" } },
                  "target": { "pvcRef": { "name": "data" } } },
    }))
    .unwrap();
    let (ctx, _) = recording_context(vec![
        (
            "snapshotpolicies",
            serde_json::to_value(policy("pg", json!([]))).unwrap(),
        ),
        (
            "repositories",
            json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
                    "metadata": { "name": "nas", "namespace": "billing", "uid": "u" },
                    "spec": { "backend": { "s3": { "bucket": "b" } },
                              "encryption": { "passwordSecretRef": { "name": "pw" } } } }),
        ),
    ]);
    for path in ["/pvc/data", "/pvc/billing/data"] {
        let named = derived_path_for_hint(&ctx, &restore, Some(path)).await;
        assert_eq!(named.as_deref(), Some(path));
    }
    // The repository is gone: a path that might be a login's is not repeated.
    let (gone, _) = recording_context(vec![]);
    let named = async |path| derived_path_for_hint(&gone, &restore, Some(path)).await;
    assert_eq!(named("/pvc/data").await.as_deref(), Some("/pvc/data"));
    assert_eq!(named("/billing/pg/pvc/data").await, None);
}

/// `source.identity` has its own field, and it takes the recorded path.
#[test]
fn the_advice_names_the_field_of_the_source() {
    for (source, wanted) in [
        (
            json!({ "fromPolicy": { "name": "pg" } }),
            " with source.fromPolicy.sourcePath set.",
        ),
        (
            json!({ "identity": { "username": "u", "hostname": "h" } }),
            " with source.identity.sourcePath set.",
        ),
        (
            json!({ "snapshotRef": { "name": "s" } }),
            "create a new Restore.",
        ),
    ] {
        let source: RestoreSource = serde_json::from_value(source).unwrap();
        let message = direct_source_path_ambiguous_message(&source, "Why.");
        assert!(message.ends_with(wanted), "{message}");
    }
}
