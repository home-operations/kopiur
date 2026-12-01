//! Failures stay per claim: an ambiguous policy fails closed, and one failed claim
//! stalls the restore without stopping its siblings.

use super::*;

/// **Test 3 — fail closed.** A policy whose two selector sources disagree on
/// `sourcePathStrategy` names no single volume for a target, so the claim must
/// FAIL with `SourcePathAmbiguous` and the `Restore` must go `Stalled`. Filling
/// it from a pathless identity — the pre-#443 behavior — would silently restore
/// whichever member kopia listed newest.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test) + CSI snapshot stack"]
async fn an_ambiguous_policy_fails_the_claim_closed_and_names_the_fix() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    if !csi_class_present_or_skip(&client, CSI_STORAGE_CLASS).await {
        return;
    }
    seed_two_member_backups(&client).await;

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let ambiguous = "e2e-popfan-ambiguous-policy";
    let restore = "e2e-popfan-ambiguous";
    let claim = "e2e-popfan-ambiguous-data";
    clear_restore(&client, restore, &[claim]).await;
    let _ = policies.delete(ambiguous, &DeleteParams::default()).await;

    // TWO selector sources that disagree on the strategy: no derivation can say
    // which member a given PVC's data lives under.
    create_idempotent(
        &policies,
        &cr(selector_policy_json(
            ambiguous,
            "PvcName",
            serde_json::json!({
                "sources": [
                    { "pvcSelector": { "labelSelector": {
                        "matchLabels": { BACKUP_LABEL_KEY: RESTORE_LABEL_VALUE } } },
                      "sourcePathStrategy": "PvcName" },
                    { "pvcSelector": { "labelSelector": {
                        "matchLabels": { BACKUP_LABEL_KEY: RESTORE_LABEL_VALUE } } },
                      "sourcePathStrategy": "PvcNamespacedName" }
                ],
                // A distinct kopia identity: the admission webhook refuses two
                // policies that resolve to the same identity in one repository,
                // and the shared fan-out policy already owns `popfanout@e2e`.
                // The identity is irrelevant to what this test proves — the
                // claim must fail closed BEFORE any snapshot is looked up.
                "identity": { "username": "popfanout-ambiguous", "hostname": "e2e" }
            }),
        )),
        "create the ambiguous selector SnapshotPolicy",
    )
    .await;

    restores
        .create(
            &PostParams::default(),
            &cr(fanout_restore_json(
                restore,
                ambiguous,
                None,
                serde_json::json!({ "populator": {} }),
            )),
        )
        .await
        .expect("create the ambiguous populator Restore");
    pvcs.create(
        &PostParams::default(),
        &cr(claiming_pvc_json(claim, CSI_STORAGE_CLASS, restore)),
    )
    .await
    .expect("create claiming PVC");

    wait_until(
        "the ambiguous claim fails closed",
        default_timeout(),
        poll_interval(),
        || async {
            let record = claims_of(&client, restore).await.get(claim).cloned();
            Ok(record.filter(|r| r.get("phase").and_then(|p| p.as_str()) == Some("Failed")))
        },
    )
    .await
    .map(|record| {
        assert_eq!(
            record.get("reason").and_then(|r| r.as_str()),
            Some("SourcePathAmbiguous"),
            "{record:#}"
        );
        let message = record
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or_default();
        assert!(
            message.contains("fromPolicy.sourcePath"),
            "the message must name the field that fixes it: {message}"
        );
    })
    .expect("an ambiguous policy must FAIL the claim, never guess a member path");

    // The Restore stalls (kstatus), so `kubectl wait`/Flux see the failure
    // rather than a restore that quietly never lands.
    wait_condition(&restores, restore, "Stalled", "True")
        .await
        .expect("a failed claim must stall the Restore");

    let _ = restores.delete(restore, &DeleteParams::default()).await;
    let _ = pvcs.delete(claim, &DeleteParams::default()).await;
    let _ = policies.delete(ambiguous, &DeleteParams::default()).await;
}

/// **Test 4 — sibling isolation and re-arm.** One claim fails while its sibling
/// still binds; deleting and re-creating the failed PVC re-arms that claim.
///
/// The failure is induced by the claim's NAME, not by an override: this claiming
/// PVC is called `e2e-popfan-missing`, so the per-PVC derivation resolves
/// `/pvc/e2e-popfan-missing` — a member path the policy never backed up — and
/// `onMissingSnapshot: Fail` with a short `waitTimeout` turns that into a
/// terminal claim failure inside the test's budget.
///
/// This is the behavior the `phase_is_terminal_at_guard` relaxation exists for:
/// before #443 a `Failed` populator short-circuited the whole reconcile, so the
/// sibling would never have been driven at all.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test) + CSI snapshot stack"]
async fn a_failed_claim_stalls_the_restore_without_stopping_its_siblings() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    if !csi_class_present_or_skip(&client, CSI_STORAGE_CLASS).await {
        return;
    }
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let (alpha, alpha_marker) = SOURCES[0];
    let restore = "e2e-popfan-sibling";
    // The good claim is named after a real member, so the derivation finds it;
    // the bad one is named after a member that was never backed up.
    let good = alpha;
    let bad = "e2e-popfan-missing";
    // Clear a previous try FIRST: `good` is the source PVC's own name, so a
    // standing leftover Restore + claiming PVC would otherwise be what the seed
    // below tries to delete and re-create.
    clear_restore(&client, restore, &[good, bad]).await;
    seed_two_member_backups(&client).await;

    restores
        .create(
            &PostParams::default(),
            &cr({
                let mut json = fanout_restore_json(
                    restore,
                    POLICY,
                    None,
                    serde_json::json!({ "populator": {} }),
                );
                // Fail closed on a missing snapshot rather than provisioning an
                // empty volume, and give the wait window no room, so the bad
                // claim reaches its terminal state inside the test's budget.
                json["spec"]["policy"] =
                    serde_json::json!({ "onMissingSnapshot": "Fail", "waitTimeout": "10s" });
                json
            }),
        )
        .await
        .expect("create the sibling-isolation Restore");
    for claim in [good, bad] {
        pvcs.create(
            &PostParams::default(),
            &cr(claiming_pvc_json(claim, CSI_STORAGE_CLASS, restore)),
        )
        .await
        .unwrap_or_else(|e| panic!("create claiming PVC {claim}: {e}"));
    }

    // The GOOD sibling binds and carries its own data even though its sibling
    // is doomed — the regression guard for the guard relaxation.
    assert_marker(
        &client,
        &format!("{good}-reader"),
        good,
        alpha_marker,
        Some(restore),
    )
    .await;

    wait_until(
        "the bad claim reaches Failed while its sibling is Populated",
        default_timeout(),
        poll_interval(),
        || async {
            let claims = claims_of(&client, restore).await;
            let bad_failed = claims
                .get(bad)
                .and_then(|r| r.get("phase"))
                .and_then(|p| p.as_str())
                == Some("Failed");
            let good_ok = claims
                .get(good)
                .and_then(|r| r.get("phase"))
                .and_then(|p| p.as_str())
                == Some("Populated");
            Ok((bad_failed && good_ok).then_some(()))
        },
    )
    .await
    .expect("one failed claim must not stop its sibling from being populated");

    // Re-arm: deleting and re-creating the claiming PVC mints a new uid, which
    // is what drops the failed record and starts the claim over.
    let _ = pvcs.delete(bad, &DeleteParams::default()).await;
    wait_until(
        "the failed claim's record is dropped with its PVC",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(claims_of(&client, restore)
                .await
                .get(bad)
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("a claim record must not outlive its claimant");
    pvcs.create(
        &PostParams::default(),
        &cr(claiming_pvc_json(bad, CSI_STORAGE_CLASS, restore)),
    )
    .await
    .expect("re-create the failed claiming PVC");
    wait_until(
        "the re-created claim is driven again",
        default_timeout(),
        poll_interval(),
        || async { Ok(claims_of(&client, restore).await.get(bad).cloned()) },
    )
    .await
    .expect("re-creating the claiming PVC must re-arm the claim");

    let _ = restores.delete(restore, &DeleteParams::default()).await;
    for claim in [good, bad] {
        let _ = pvcs.delete(claim, &DeleteParams::default()).await;
    }
}
