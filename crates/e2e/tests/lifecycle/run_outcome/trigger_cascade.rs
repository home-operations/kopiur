//! The end of `manual_trigger_holds_until_success`: a foreground policy
//! delete removes the trigger children only through the operator's stamped
//! `onPolicyDelete: Retain` cascade, and their KOPIA snapshots survive it.

use kopiur_api::consts::{
    CATALOG_SCAN_REQUESTED_ANNOTATION, ORIGIN_LABEL, PRUNED_BY_ANNOTATION, SNAPSHOT_ID_LABEL,
};
use kube::api::ListParams;

use super::trigger::wait_gone;
use super::*;

/// No-ownerRef regression guard, end to end. A FOREGROUND policy delete
/// (Argo CD's default prune) hands every ownerRef'd dependent to garbage
/// collection, which deletes it UNSTAMPED — its finalizer would then delete
/// the kopia snapshot under the produced `Delete` default. Without an
/// ownerRef, the only thing that removes a trigger child is the operator's
/// own `onPolicyDelete: Retain` cascade, which STAMPS `pruned-by:
/// policy-cascade` first (routing the finalizer to retain the kopia
/// snapshot). Hold the succeeded children with a test finalizer so the
/// stamp can be read once the policy is gone, then prove the kopia snapshots
/// outlived their CRs. `children` are the succeeded trigger children as
/// `(name, kopiaSnapshotID)`.
pub(super) async fn cascade_keeps_kopia_snapshots(
    client: &Client,
    policy: &str,
    children: &[(String, String)],
) {
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    for (child, _) in children {
        hold(&snapshots, child).await;
    }
    policies
        .delete(policy, &DeleteParams::foreground())
        .await
        .expect("foreground-delete the policy");
    wait_until(
        &format!("policy {policy} gone"),
        default_timeout(),
        poll_interval(),
        || async { Ok(policies.get_opt(policy).await?.is_none().then_some(())) },
    )
    .await
    .expect("the policy should finish its foreground deletion");
    for (child, _) in children {
        assert_stamped_then_release(&snapshots, child).await;
    }
    for (child, _) in children {
        wait_gone(&snapshots, child).await;
    }
    request_catalog_scan(client).await;
    for (_, id) in children {
        assert_discovered_then_clean(&snapshots, id).await;
    }
}

/// The held `child` is terminating and stamped `pruned-by: policy-cascade`
/// (the Retain cascade, kopia snapshot kept); then release the hold.
async fn assert_stamped_then_release(snapshots: &Api<Snapshot>, child: &str) {
    let snap = snapshots
        .get_opt(child)
        .await
        .expect("get trigger child")
        .unwrap_or_else(|| panic!("held trigger child {child} vanished"));
    assert!(
        snap.metadata.deletion_timestamp.is_some(),
        "the policy's Retain cascade deletes its trigger child {child}"
    );
    assert_eq!(
        snap.annotations()
            .get(PRUNED_BY_ANNOTATION)
            .map(String::as_str),
        Some("policy-cascade"),
        "trigger child {child} must be removed by the operator's stamped Retain cascade \
         (kopia snapshot kept), never by an unstamped GC delete; annotations: {:?}",
        snap.annotations()
    );
    super::cleanup::release_hold(snapshots, child).await;
}

/// The invariant the stamp exists for: the KOPIA snapshots of Retain-cascaded
/// children are still in the repository. With their CRs gone, an on-demand
/// catalog scan of `e2e-repo` re-materializes each surviving kopia snapshot as
/// a `discovered` Snapshot row labelled with its id. Request that scan and
/// wait until it is honored.
async fn request_catalog_scan(client: &Client) {
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let token = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    repos
        .patch(
            REPO,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({ "metadata": { "annotations": {
                CATALOG_SCAN_REQUESTED_ANNOTATION: token
            } } })),
        )
        .await
        .expect("request a catalog scan of e2e-repo");
    let honored = |s: &serde_json::Value| {
        s.pointer("/catalog/scanRequestHonored")
            .and_then(|v| v.as_str())
            == Some(token.as_str())
    };
    wait_status(
        &repos,
        REPO,
        &format!("catalog scan {token} honored"),
        honored,
    )
    .await;
}

/// The names of the `discovered` Snapshot rows matching `lp`.
async fn discovered_rows_for(
    snapshots: &Api<Snapshot>,
    lp: &ListParams,
) -> kube::Result<Vec<String>> {
    Ok(snapshots
        .list(lp)
        .await?
        .items
        .into_iter()
        .filter(|r| r.labels().get(ORIGIN_LABEL).map(String::as_str) == Some("discovered"))
        .map(|r| r.name_any())
        .collect())
}

/// Kopia snapshot `id` is still in the repository: a `discovered` row for it
/// appears. Rows are matched STRICTLY by `id` (the shared repo holds other
/// scenarios' leftovers, which the scan materializes too), and exactly those
/// rows are deleted afterwards — a discovered row's deletion is forced
/// `Retain`, so the kopia data is untouched, and the prefix purge would not
/// match them.
async fn assert_discovered_then_clean(snapshots: &Api<Snapshot>, id: &str) {
    let selector = format!("{SNAPSHOT_ID_LABEL}={id}");
    let lp = ListParams::default().labels(&selector);
    let lp = &lp;
    let rows = wait_until(
        &format!("a discovered Snapshot row for kopia snapshot {id}"),
        default_timeout(),
        poll_interval(),
        || async move {
            let rows = discovered_rows_for(snapshots, lp).await?;
            Ok((!rows.is_empty()).then_some(rows))
        },
    )
    .await
    .unwrap_or_else(|e| {
        panic!(
            "a Retain-cascaded trigger child's kopia snapshot {id} must still be in the \
             repository: {e}"
        )
    });
    for row in &rows {
        let _ = snapshots.delete(row, &DeleteParams::default()).await;
    }
    wait_until(
        &format!("discovered rows for {id} cleaned up"),
        default_timeout(),
        poll_interval(),
        || async move { Ok(snapshots.list(lp).await?.items.is_empty().then_some(())) },
    )
    .await
    .unwrap_or_else(|e| panic!("clean up the discovered rows {rows:?}: {e}"));
}

/// Add [`HOLD_FINALIZER`] to `name`, keeping its existing finalizers (merge
/// patch replaces the array, so it is re-sent whole under the read
/// `resourceVersion`).
/// A `409 Conflict` (the operator wrote the object between the read and the
/// patch) re-reads and retries, a few times.
async fn hold(api: &Api<Snapshot>, name: &str) {
    const ATTEMPTS: usize = 5;
    for attempt in 1..=ATTEMPTS {
        let obj = api.get(name).await.expect("get Snapshot to hold");
        let mut finalizers = obj.metadata.finalizers.clone().unwrap_or_default();
        finalizers.push(HOLD_FINALIZER.to_string());
        let patched = api
            .patch(
                name,
                &PatchParams::default(),
                &Patch::Merge(serde_json::json!({ "metadata": {
                    "finalizers": finalizers,
                    "resourceVersion": obj.metadata.resource_version,
                } })),
            )
            .await;
        match patched {
            Ok(_) => return,
            Err(kube::Error::Api(e)) if e.code == 409 && attempt < ATTEMPTS => {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => panic!("hold {name} with {HOLD_FINALIZER}: {e}"),
        }
    }
}
