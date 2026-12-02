use super::*;

#[test]
fn scope_flag_suffix_matches_kubectl_flags() {
    assert_eq!(Scope::Namespace("media".into()).flag_suffix(), " -n media");
    assert_eq!(Scope::All.flag_suffix(), " -A");
}

#[test]
fn merge_patch_params_carries_the_managers_name_and_never_forces() {
    let params = merge_patch_params("kubectl-kopiur");
    assert_eq!(params.field_manager.as_deref(), Some("kubectl-kopiur"));
    assert!(!params.force, "a merge patch must not force-take ownership");
    assert!(!params.dry_run);
}

#[test]
fn scope_namespace_all_is_none_namespace_is_some() {
    assert_eq!(Scope::All.namespace(), None);
    assert_eq!(Scope::Namespace("media".into()).namespace(), Some("media"));
}

/// `scoped_api` builds a namespaced `Api` under `-n` and a cluster-wide one
/// under `-A` — observable in the request path.
#[tokio::test]
async fn scoped_api_follows_the_list_scope() {
    let log = crate::testutil::RequestLog::default();
    let client = crate::testutil::mock_client(log.clone(), |_m, _p| {
        (
            http::StatusCode::OK,
            serde_json::json!({ "kind": "SnapshotList", "apiVersion": "kopiur.home-operations.com/v1alpha1", "metadata": {}, "items": [] }),
        )
    });
    for scope in [Scope::Namespace("media".into()), Scope::All] {
        let ctx = OpsCtx {
            client: client.clone(),
            namespace: "media".into(),
            scope,
            field_manager: "t".into(),
        };
        let api: Api<kopiur_api::Snapshot> = ctx.scoped_api();
        api.list(&Default::default()).await.expect("list");
    }
    let log = log.lock().unwrap();
    assert!(
        log[0].starts_with(
            "GET /apis/kopiur.home-operations.com/v1alpha1/namespaces/media/snapshots"
        ),
        "{log:?}"
    );
    assert!(
        log[1].starts_with("GET /apis/kopiur.home-operations.com/v1alpha1/snapshots"),
        "{log:?}"
    );
}
