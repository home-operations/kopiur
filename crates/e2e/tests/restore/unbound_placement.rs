//! #832: a `Restore` into an UNBOUND `WaitForFirstConsumer` claim places its
//! mover — and therefore the node-local volume it provisions — with the
//! recipe's own `mover.nodeSelector`, even under `sourceColocation.mode: Required`.

use super::*;

use k8s_openapi::api::core::v1::{Node, PersistentVolume};

const UP_SUBPATH: &str = "unboundplace";
const UP_REPO: &str = "e2e-up-repo";
const UP_CFG: &str = "e2e-up-cfg";
const UP_BACKUP: &str = "e2e-up-snap";
const UP_PVC: &str = "e2e-up-target";
const UP_RESTORE: &str = "e2e-up-restore";
const HOSTNAME: &str = "kubernetes.io/hostname";
const SELECTED_NODE: &str = "volume.kubernetes.io/selected-node";

/// The node a cluster node's `kubernetes.io/hostname` label names. The LAST one
/// in name order, so on a multi-node cluster the pick is deliberate, not
/// whatever the scheduler would have chosen first.
async fn target_hostname(client: &Client) -> String {
    let nodes: Api<Node> = Api::all(client.clone());
    let mut names: Vec<String> = nodes
        .list(&Default::default())
        .await
        .expect("list nodes")
        .items
        .into_iter()
        .filter_map(|n| n.metadata.labels.and_then(|l| l.get(HOSTNAME).cloned()))
        .collect();
    names.sort();
    names.pop().expect("the cluster has a node")
}

/// The `kubernetes.io/hostname` `In` values of a PV's required node affinity
/// (how a node-local provisioner records where the volume lives).
fn pv_hostnames(pv: &PersistentVolume) -> Vec<String> {
    pv.spec
        .as_ref()
        .and_then(|s| s.node_affinity.as_ref())
        .and_then(|a| a.required.as_ref())
        .map(|r| {
            r.node_selector_terms
                .iter()
                .flat_map(|t| t.match_expressions.clone().unwrap_or_default())
                .filter(|e| e.key == HOSTNAME)
                .flat_map(|e| e.values.unwrap_or_default())
                .collect()
        })
        .unwrap_or_default()
}

/// The reported use case end to end. Before the fix the repository's
/// `sourceColocation.mode: Required` refused the unbound claim ("could not
/// determine which node it is attached to") and requeued FOREVER — the mover is
/// the claim's first consumer, so no node could ever appear — and this test
/// timed out at `wait_phase(.., "Completed")`. Without per-recipe placement the
/// volume landed wherever the mover happened to schedule.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn restore_into_an_unbound_wffc_claim_lands_on_the_recipe_node_even_when_required() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    common::ensure_repo(&client, UP_SUBPATH).await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Rerun hygiene: the target must start UNBOUND, so it is always recreated.
    cleanup_restore(&restores, UP_RESTORE).await;
    let _ = pvcs.delete(UP_PVC, &DeleteParams::default()).await;
    wait_until(
        "previous target claim gone",
        default_timeout(),
        poll_interval(),
        || async { Ok(pvcs.get_opt(UP_PVC).await?.is_none().then_some(())) },
    )
    .await
    .expect("a previous run's target claim must clear");

    // 1. A backup to restore from. The shared `e2e-src` is a static hostPath PV
    //    with no node of its own, so it is backed up under the default `Auto`.
    if repos.get_opt(UP_REPO).await.ok().flatten().is_none() {
        let repo = common::repository_json(UP_REPO, UP_SUBPATH, serde_json::json!({}));
        let _ = repos.create(&PostParams::default(), &cr(repo)).await;
    }
    wait_phase(&repos, UP_REPO, "Ready")
        .await
        .expect("Repository should reach Ready");
    if configs.get_opt(UP_CFG).await.ok().flatten().is_none() {
        let cfg = snapshot_policy_json(
            E2E_NAMESPACE,
            UP_CFG,
            "Repository",
            UP_REPO,
            serde_json::json!({}),
        );
        let _ = configs.create(&PostParams::default(), &cr(cfg)).await;
    }
    if backups.get_opt(UP_BACKUP).await.ok().flatten().is_none() {
        let backup = snapshot_json_unlabelled(E2E_NAMESPACE, UP_BACKUP, UP_CFG, retain());
        let _ = backups.create(&PostParams::default(), &cr(backup)).await;
    }
    wait_phase(&backups, UP_BACKUP, "Succeeded")
        .await
        .expect("the backup should succeed");

    // 2. Now make co-location strict: the case that used to requeue forever.
    repos
        .patch(
            UP_REPO,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "spec": { "moverDefaults": { "sourceColocation": { "mode": "Required" } } }
            })),
        )
        .await
        .expect("set sourceColocation.mode=Required");
    wait_phase(&repos, UP_REPO, "Ready")
        .await
        .expect("Repository should stay Ready");

    // 3. A fresh claim on the default (WaitForFirstConsumer, node-local) class:
    //    nothing is provisioned until its first consumer schedules.
    pvcs.create(
        &PostParams::default(),
        &kopiur_e2e::builders::dynamic_pvc(E2E_NAMESPACE, UP_PVC, "64Mi"),
    )
    .await
    .expect("create the unbound target claim");
    let fresh = pvcs.get(UP_PVC).await.expect("read target claim");
    assert!(
        fresh
            .spec
            .as_ref()
            .and_then(|s| s.volume_name.as_ref())
            .is_none(),
        "the target must start unbound (WaitForFirstConsumer)"
    );

    // 4. Restore into it, choosing the node.
    let node = target_hostname(&client).await;
    let restore = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": UP_RESTORE, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": UP_REPO },
            "source": { "snapshotRef": { "name": UP_BACKUP } },
            "target": { "pvcRef": { "name": UP_PVC } },
            "mover": { "nodeSelector": { HOSTNAME: node } }
        }
    });
    restores
        .create(&PostParams::default(), &cr(restore))
        .await
        .expect("create Restore");
    // Read the Job while it certainly exists (before any TTL can reap it). Before
    // the fix no Job was ever created: the Restore requeued on MissingNode.
    let job = wait_for_job(&jobs, UP_RESTORE).await;
    wait_phase(&restores, UP_RESTORE, "Completed")
        .await
        .expect("an unbound claim under Required must restore, not requeue forever");

    // 5. The recipe's placement reached the mover pod...
    let selector = job
        .spec
        .as_ref()
        .and_then(|s| s.template.spec.as_ref())
        .and_then(|p| p.node_selector.clone())
        .unwrap_or_default();
    assert_eq!(
        selector.get(HOSTNAME),
        Some(&node),
        "mover.nodeSelector must reach the restore pod"
    );

    // ...and so the volume was provisioned on that node, for good.
    let bound = pvcs.get(UP_PVC).await.expect("read target claim");
    let selected = bound
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get(SELECTED_NODE).cloned());
    assert_eq!(
        selected.as_ref(),
        Some(&node),
        "provisioned for the chosen node"
    );
    let pv_name = bound
        .spec
        .as_ref()
        .and_then(|s| s.volume_name.clone())
        .expect("the restore bound the claim");
    let pvs: Api<PersistentVolume> = Api::all(client.clone());
    let pv = pvs.get(&pv_name).await.expect("read the provisioned PV");
    let hosts = pv_hostnames(&pv);
    assert!(
        hosts.is_empty() || hosts.contains(&node),
        "a node-local PV must live on the chosen node; got {hosts:?}"
    );

    cleanup_restore(&restores, UP_RESTORE).await;
}
