//! Restore populator: the target form, binding and restoring, and the recreated-restore no-op.

use super::*;

/// `Restore.spec.target.populator: {}` (ADR-0005 §9): the explicit passive-populator
/// target form is accepted and threads through to a restore mover Job. (The empty
/// `target` form was removed; this proves the replacement form is wired.)
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn restore_populator_target_form_is_accepted() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed(
        &client,
        "e2e-pop-repo",
        "e2e-pop-policy",
        "e2e-pop-seed",
        "populator",
    )
    .await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-pop-restore";
    restores
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Restore",
                "metadata": { "name": name, "namespace": E2E_NAMESPACE },
                "spec": {
                    "repository": { "kind": "Repository", "name": "e2e-pop-repo" },
                    "source": { "snapshotRef": { "name": "e2e-pop-seed" } },
                    "target": { "populator": {} }
                }
            })),
        )
        .await
        .expect("create Restore with target.populator:{} (the explicit populator form)");

    // Populator mode is PASSIVE (ADR-0005 §9): the Restore is admitted and parks in
    // `AwaitingClaim` until a PVC references it via `dataSourceRef` — it does NOT eagerly
    // build a mover Job. Asserting it reaches `AwaitingClaim=True` proves the explicit
    // `target.populator: {}` form is accepted and wired through to the populator machine.
    wait_condition(&restores, name, "AwaitingClaim", "True")
        .await
        .expect(
            "a populator Restore must reach AwaitingClaim=True (passive, awaiting a PVC claim)",
        );
    let _ = restores.delete(name, &DeleteParams::default()).await;
}

/// Shared body for the populator data-integrity tests (ADR-0005 §9): given an
/// already-seeded `repo`/`seed`, create a populator `Restore`, a claiming PVC whose
/// `dataSourceRef` points at it on `storage_class`, and a reader pod that asserts the
/// seed source's `a.txt`. The pod schedules the claim (also producing the `selected-node`
/// a `WaitForFirstConsumer` class needs) and can only run once the claim BINDS, so its
/// success proves BOTH the prime→consumer rebind and the restored bytes. Then assert the
/// `Restore` settles `Completed` — the regression guard for the #121 wedge, where the
/// mover stamped `Completed` before the rebind, leaving the claim `Pending` forever.
/// `prefix` namespaces the per-test object names so the binding-mode variants don't clash.
async fn assert_populator_binds_and_restores(
    client: &kube::Client,
    storage_class: &str,
    repo: &str,
    seed: &str,
    prefix: &str,
) {
    let populated = populate_claim(client, storage_class, repo, seed, prefix).await;
    populated.cleanup(client).await;
}

/// One populator `Restore` + one claiming PVC, driven to completion — the
/// single-claim shape most of these scenarios want, over the N-claim
/// [`populate_claims`] the fan-out (#443) generalized it into. The reader asserts
/// `a.txt`, which is "hello kopiur e2e" in the seed source.
async fn populate_claim(
    client: &kube::Client,
    storage_class: &str,
    repo: &str,
    seed: &str,
    prefix: &str,
) -> PopulatedClaims {
    let restore_name = format!("{prefix}-restore");
    let claim = format!("{prefix}-data");
    populate_claims(
        client,
        storage_class,
        &restore_name,
        populator_restore_json(&restore_name, repo, seed),
        &[ClaimSpec {
            name: &claim,
            path: "a.txt",
            expect: "hello kopiur e2e",
        }],
    )
    .await
}

/// ADR-0005 §9 end-to-end (Immediate binding): a PVC whose `dataSourceRef` claims a
/// populator `Restore` is filled via the prime-PVC/rebind handshake and binds carrying
/// the snapshot's data (the seed source's `a.txt`).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install + CSI snapshot stack"]
async fn restore_populator_binds_pvc_and_restores_data() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    // Needs a populator-aware CSI provisioner whose external-provisioner defers to a
    // populator `dataSourceRef` (the default local-path would bind the claim to an empty
    // volume). The harness installs `csi-hostpath-sc` via the snapshot-stack step.
    if !csi_class_present_or_skip(&client, CSI_STORAGE_CLASS).await {
        return;
    }

    ensure_seed(
        &client,
        "e2e-pop2-repo",
        "e2e-pop2-policy",
        "e2e-pop2-seed",
        "populator2",
    )
    .await;

    assert_populator_binds_and_restores(
        &client,
        CSI_STORAGE_CLASS,
        "e2e-pop2-repo",
        "e2e-pop2-seed",
        "e2e-pop2",
    )
    .await;
}

/// ADR-0005 §9 end-to-end (WaitForFirstConsumer binding): the late-binding path of the
/// populator handshake. The claim only gets a `selected-node` once the reader pod
/// schedules it; the controller then pins the prime PVC to that node (the
/// `consumer_storage_class_is_wffc` / `AwaitingPodSchedule` path in restore.rs) before
/// restoring + rebinding. Reuses the `populator2` seed (restores are read-only and the
/// tests run sequentially), with its own object names + the WFFC StorageClass.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install + CSI snapshot stack"]
async fn restore_populator_wffc_binds_pvc_and_restores_data() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    if !csi_class_present_or_skip(&client, CSI_STORAGE_CLASS_WFFC).await {
        return;
    }

    ensure_seed(
        &client,
        "e2e-pop2-repo",
        "e2e-pop2-policy",
        "e2e-pop2-seed",
        "populator2",
    )
    .await;

    assert_populator_binds_and_restores(
        &client,
        CSI_STORAGE_CLASS_WFFC,
        "e2e-pop2-repo",
        "e2e-pop2-seed",
        "e2e-pop3",
    )
    .await;
}

/// #233: re-creating a populator `Restore` whose claiming PVC is ALREADY bound must be a
/// no-op — no prime PVC, no mover run — and must reap any orphaned prime left behind.
///
/// This is the GitOps sequence that bit the reporter at fleet scale: a `ClusterRepository`
/// rebuild pruned and re-applied all 49 `Restore` CRs at once, while their target PVCs
/// stayed Bound and their apps kept running. Each recreated `Restore` provisioned a
/// `prime-<uid>` PVC and ran a FULL restore into it — a prime that can never be adopted (a
/// CSI populator only hands volumes to UNBOUND claims), so it sat `Bound` forever: 120 GiB
/// of orphaned copies, plus 49 pointless repository reads.
///
/// The test manufactures the orphan explicitly (a `prime-<consumer-uid>` PVC carrying the
/// operator's populate label) so the reap path is exercised deterministically, then asserts
/// the recreated `Restore` completes as `TargetAlreadyBound` having touched nothing.
///
/// Red on the pre-fix controller: a freshly re-created CR has no phase, so the old
/// `Completed && bound` short-circuit doesn't fire, and it adopts the prime and runs a
/// mover into it — failing both the "no populate Job" and "prime is gone" assertions.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install + CSI snapshot stack"]
async fn recreated_populator_restore_over_bound_claim_is_noop_and_reaps_orphaned_prime() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    if !csi_class_present_or_skip(&client, CSI_STORAGE_CLASS).await {
        return;
    }

    ensure_seed(
        &client,
        "e2e-pop2-repo",
        "e2e-pop2-policy",
        "e2e-pop2-seed",
        "populator2",
    )
    .await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // 1. A normal, successful populate: the claim ends up Bound with the restored data.
    let populated = populate_claim(
        &client,
        CSI_STORAGE_CLASS,
        "e2e-pop2-repo",
        "e2e-pop2-seed",
        "e2e-pop4",
    )
    .await;

    let claim = pvcs
        .get(&populated.claims[0])
        .await
        .expect("the claiming PVC exists");
    let consumer_uid = claim.metadata.uid.clone().expect("claim uid");
    let live_volume = claim
        .spec
        .as_ref()
        .and_then(|s| s.volume_name.clone())
        .expect("the claim is bound to a PV");

    // 2. GitOps prunes the Restore. The claim stays Bound; the app keeps running.
    restores
        .delete(&populated.restore, &DeleteParams::default())
        .await
        .expect("delete the Restore");
    wait_until(
        "the pruned Restore is gone",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(restores
                .get_opt(&populated.restore)
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the Restore is pruned");

    // 3. Manufacture the ≤0.7.x orphan: a prime PVC keyed to the consumer's uid, carrying
    //    the operator's populate label — exactly what the buggy path left Bound forever.
    let orphan_prime = format!("prime-{consumer_uid}");
    pvcs.create(
        &PostParams::default(),
        &cr(serde_json::json!({
            "apiVersion": "v1",
            "kind": "PersistentVolumeClaim",
            "metadata": {
                "name": orphan_prime,
                "namespace": E2E_NAMESPACE,
                "labels": { "kopiur.home-operations.com/op": "restore-populate" },
            },
            "spec": {
                "accessModes": ["ReadWriteOnce"],
                "storageClassName": CSI_STORAGE_CLASS,
                "resources": { "requests": { "storage": "1Gi" } },
            }
        })),
    )
    .await
    .expect("create the orphaned prime PVC");

    // 4. Flux re-applies the identical Restore over the still-bound claim.
    restores
        .create(
            &PostParams::default(),
            &cr(populator_restore_json(
                &populated.restore,
                "e2e-pop2-repo",
                "e2e-pop2-seed",
            )),
        )
        .await
        .expect("re-create the populator Restore");

    // 5. It completes as a truthful no-op: phase AND conditions agree (the reported bug had
    //    `phase: Completed` frozen against `Ready=False/PopulatingPrimePvc` for days).
    wait_phase(&restores, &populated.restore, "Completed")
        .await
        .expect("the re-created Restore completes without populating anything");
    let ready = wait_condition(&restores, &populated.restore, "Ready", "True")
        .await
        .expect("Ready=True: the no-op is a settled, healthy outcome");
    assert_eq!(
        ready.get("reason").and_then(|r| r.as_str()),
        Some("TargetAlreadyBound"),
        "the completion must say WHY nothing happened: {ready:#}"
    );

    // 6. The orphaned prime is reaped — the whole point of #233.
    wait_until(
        "the orphaned prime PVC is reaped",
        default_timeout(),
        poll_interval(),
        || async { Ok(pvcs.get_opt(&orphan_prime).await?.is_none().then_some(())) },
    )
    .await
    .expect("the prime PVC that can never be adopted is deleted, not left Bound forever");

    // 7. No mover ran: a full restore into an unadoptable prime is exactly the wasted work
    //    (49 pointless repository reads, at fleet scale) the fix eliminates.
    //    Matched by PREFIX, not by the exact legacy name: since #443 each claim's
    //    populate Job is `{restore}-populate-{hash(claim uid)}`, so a `get_opt` on the
    //    bare `{restore}-populate` would return `None` no matter how many movers ran
    //    and this assertion would silently stop guarding anything.
    let populate_prefix = format!("{}-populate", populated.restore);
    let stray: Vec<String> = jobs
        .list(&ListParams::default())
        .await
        .expect("list jobs")
        .items
        .into_iter()
        .filter_map(|j| j.metadata.name)
        .filter(|n| n.starts_with(&populate_prefix))
        .collect();
    assert!(
        stray.is_empty(),
        "no populate Job may be created for an already-bound claim, found {stray:?}"
    );

    // 8. The live volume was never touched.
    let after = pvcs
        .get(&populated.claims[0])
        .await
        .expect("claim still exists");
    assert_eq!(
        after.spec.as_ref().and_then(|s| s.volume_name.clone()),
        Some(live_volume),
        "the app's bound volume must be left exactly as it was"
    );

    populated.cleanup(&client).await;
}
