//! Snapshot deletion still works when its policy was deleted first.

use super::*;

/// Delete `name` and WAIT until it is gone, stripping its finalizers if it sits
/// terminating — a previous try's object, which this test only removes so the
/// retry starts clean. Never used on an object the test is asserting about.
async fn purge<K>(api: &Api<K>, name: &str)
where
    K: kube::Resource + Clone + DeserializeOwned + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    let _ = api.delete(name, &DeleteParams::default()).await;
    wait_until(
        &format!("leftover {name} is gone"),
        default_timeout(),
        poll_interval(),
        || async {
            let Some(obj) = api.get_opt(name).await? else {
                return Ok(Some(()));
            };
            if obj.meta().deletion_timestamp.is_some() {
                let _ = api
                    .patch(
                        name,
                        &PatchParams::default(),
                        &Patch::Merge(serde_json::json!({ "metadata": { "finalizers": null } })),
                    )
                    .await;
            }
            Ok(None)
        },
    )
    .await
    .unwrap_or_else(|e| panic!("a previous try's {name} must clear before the retry: {e}"));
}

/// **The stuck-finalizer guard (#255), now via the policy-cascade Delete mode.** Delete
/// the `SnapshotPolicy` and let its `onPolicyDelete: Delete` cascade remove the child,
/// and a `deletionPolicy: Delete` Snapshot must still finish deleting its kopia snapshot
/// with the recipe already gone.
///
/// On this branch a config-labeled child is owned by the policy-deletion cascade, so the
/// old flow (delete the policy, then explicitly delete the Snapshot) no longer applies:
/// under the default `onPolicyDelete: Retain` the cascade would quiet-RELEASE the child
/// without a kopia delete (a different guarantee). Setting `onPolicyDelete: Delete` makes
/// the cascade issue an UNSTAMPED external delete for the child — the same external
/// deletion a bare `kubectl delete snapshot` would, but triggered BY the policy's own
/// removal — so this one scenario exercises BOTH #255 and the cascade Delete path
/// end-to-end. Nothing forces a user to delete the Snapshot before the policy. Once the
/// run succeeds its projected copy is reaped, so the delete Job must re-project — and the
/// opt-in that authorizes that lives ONLY on the recipe. Reading an absent recipe as
/// "projection off" sent the delete Job hunting for the ClusterRepository's canonical
/// Secret name in the workload namespace, which projection exists precisely because
/// nobody put there: `MissingDependency` every 30s, finalizer held, forever.
///
/// The fix pins the opt-in into `status.resolved.credentialProjection` at run time, so
/// assert the pin too — without it this test would still pass the day someone
/// "fixes" the symptom by defaulting a gone recipe to projection-on, which would
/// silently mint credentials in namespaces that never opted in.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn snapshot_deletion_survives_a_policy_deleted_first() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::ProjectionNs])
        .await
        .expect("provision MinIO + projection namespace (source PVC, no creds Secret)");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let configs: Api<SnapshotPolicy> = Api::namespaced(client.clone(), PROJECTION_NS);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), PROJECTION_NS);

    let crepo = "e2e-proj-orphan-crepo";
    let cfg = "e2e-proj-orphan-cfg";
    let backup = "e2e-proj-orphan-backup";

    // A failed try leaves all three behind — the Snapshot pinned by its cleanup
    // finalizer, which is exactly the state this test asserts against — and a
    // retry then dies `AlreadyExists` on the ClusterRepository before reaching
    // anything it retries. Purge them first, child before parent.
    purge(&backups, backup).await;
    purge(&configs, cfg).await;
    purge(&crepos, crepo).await;

    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(crepo, "kopiur-proj-orphan")),
        )
        .await
        .expect("create ClusterRepository");
    wait_phase(&crepos, crepo, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");

    // onPolicyDelete: Delete — deleting the policy issues an UNSTAMPED external delete
    // for the config-labeled child (not the default quiet-retain cascade), so the child's
    // finalizer runs the real kopia delete with the recipe gone: the #255 property, now
    // reached through the cascade's Delete mode.
    let mut cfg_spec = backup_config_json(PROJECTION_NS, cfg, crepo, true);
    cfg_spec["spec"]["deletion"] = serde_json::json!({ "onPolicyDelete": "Delete" });
    configs
        .create(&PostParams::default(), &cr(cfg_spec))
        .await
        .expect("create projection-on SnapshotPolicy with onPolicyDelete: Delete");
    // deletionPolicy: Delete is what arms the cleanup finalizer — the whole point.
    let backup_spec = snapshot_json_unlabelled(
        PROJECTION_NS,
        backup,
        cfg,
        serde_json::json!({ "deletionPolicy": "Delete" }),
    );
    backups
        .create(&PostParams::default(), &cr(backup_spec))
        .await
        .expect("create deletable Snapshot");
    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("Snapshot should reach Succeeded via projected credentials");

    // The run pinned the opt-in it actually executed under. This is the state the
    // delete path reads once the recipe is gone.
    let status = status_json(&backups, backup).await;
    assert_eq!(
        status
            .get("resolved")
            .and_then(|r| r.get("credentialProjection"))
            .and_then(|p| p.get("enabled"))
            .and_then(|e| e.as_bool()),
        Some(true),
        "the run must pin its credentialProjection opt-in into status.resolved — the \
         deletion path has no other honest source once the SnapshotPolicy is gone: {status:#}"
    );

    // The reap is what makes this hard: the run's projected copy is GONE, so the
    // delete Job must re-project from scratch rather than reuse a lingering Secret.
    wait_until(
        &format!("{backup} status.cleanup.credsReapedAt stamped"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&backups, backup).await;
            Ok(s.get("cleanup")
                .and_then(|c| c.get("credsReapedAt"))
                .is_some()
                .then_some(()))
        },
    )
    .await
    .expect("the projected copy must be reaped once the run is terminal");

    // Delete ONLY the recipe. Its `onPolicyDelete: Delete` cascade issues an unstamped
    // external delete for the config-labeled child — the test never touches the Snapshot.
    configs
        .delete(cfg, &DeleteParams::default())
        .await
        .expect("delete the SnapshotPolicy (its Delete cascade removes the child)");
    wait_until(
        &format!("SnapshotPolicy {cfg} gone"),
        default_timeout(),
        poll_interval(),
        || async { Ok(configs.get_opt(cfg).await?.is_none().then_some(())) },
    )
    .await
    .expect("the SnapshotPolicy should delete cleanly once its cascade drains");

    // The child is removed by the cascade, with the recipe already gone: it must
    // re-project creds against the PINNED opt-in, run its delete Job, and release the
    // finalizer. A released `snapshot-cleanup` finalizer (CR gone) is the kopia-side
    // proof — a `deletionPolicy: Delete` external deletion under the breaker threshold
    // resolves to DeleteSnapshot, so the finalizer only clears once the real kopia
    // snapshot delete succeeded (an orphan/retain would never contact the repo).
    wait_until(
        &format!("{backup} removed by the onPolicyDelete cascade"),
        default_timeout(),
        poll_interval(),
        || async { Ok(backups.get_opt(backup).await?.is_none().then_some(())) },
    )
    .await
    .expect(
        "the Snapshot must finish deleting with its SnapshotPolicy already gone — before \
         #255 it hung on kopiur.home-operations.com/snapshot-cleanup forever, because the \
         delete path read the absent recipe as 'projection off' and then demanded a \
         namespace-local Secret that projection was the only thing supplying. Here the \
         cascade's Delete mode is what issues the external delete, so this also covers the \
         policy-cascade Delete path end-to-end",
    );

    let _ = crepos.delete(crepo, &DeleteParams::default()).await;
}
