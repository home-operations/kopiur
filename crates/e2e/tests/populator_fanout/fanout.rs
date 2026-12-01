//! One populator `Restore` fans out to every claiming PVC, each with its own data.

use super::*;

/// **Test 1 — the reported bug.** Two labelled CSI PVCs backed up under one
/// `pvcSelector` policy, both deleted, then ONE populator `Restore` re-creates
/// BOTH — each carrying ITS OWN marker.
///
/// Fails on the pre-#443 code twice over: the second claim never binds (its
/// reader pod never schedules, so `populate_claims` times out), and the first
/// claim can come back holding the other volume's bytes (its reader's `test`
/// fails).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test) + CSI snapshot stack"]
async fn one_populator_restore_fills_every_claiming_pvc_with_its_own_data() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    if !csi_class_present_or_skip(&client, CSI_STORAGE_CLASS).await {
        return;
    }

    let restore = "e2e-popfan-restore";
    let claims: Vec<&str> = SOURCES.iter().map(|(name, _)| *name).collect();
    clear_restore(&client, restore, &claims).await;
    seed_two_member_backups(&client).await;

    // ONE Restore, TWO claiming PVCs. Each reader asserts its OWN marker — a
    // claim filled from a sibling's snapshot fails here, which is the whole
    // point of the per-PVC source path.
    let specs: Vec<ClaimSpec<'_>> = SOURCES
        .iter()
        .map(|(name, marker)| ClaimSpec {
            name,
            path: "marker.txt",
            expect: marker,
        })
        .collect();
    let populated = populate_claims(
        &client,
        CSI_STORAGE_CLASS,
        restore,
        fanout_restore_json(
            restore,
            POLICY,
            None,
            serde_json::json!({ "populator": {} }),
        ),
        &specs,
    )
    .await;

    // The per-claim record is the user-visible surface of the fan-out.
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let claims_map = claims_of(&client, restore).await;
    assert_eq!(
        claims_map.len(),
        2,
        "status.claims must carry one entry per claiming PVC: {claims_map:#?}"
    );
    for (name, marker) in SOURCES {
        let record = claims_map
            .get(name)
            .unwrap_or_else(|| panic!("status.claims.{name} missing: {claims_map:#?}"));
        assert_eq!(
            record.get("phase").and_then(|p| p.as_str()),
            Some("Populated"),
            "claim {name} must report Populated: {record:#}"
        );
        // The audit trail: each claim records the member path it read, so a
        // cross-volume restore is visible in `kubectl get restore -o yaml` and
        // not only in the bytes. `{marker}` is only here to name the volume in
        // the failure message.
        let path = record
            .get("sourcePath")
            .and_then(|p| p.as_str())
            .unwrap_or_default();
        assert!(
            path.ends_with(name),
            "claim {name} (marker {marker}) must record its OWN source path, got {path:?}"
        );
    }

    let ready = wait_condition(&restores, restore, "Ready", "True")
        .await
        .expect("a fully populated fan-out Restore must reach Ready=True");
    assert_eq!(
        ready.get("reason").and_then(|r| r.as_str()),
        Some("RestoreSucceeded"),
        "{ready:#}"
    );
    // `AwaitingClaim` must be cleared once claims exist — a standing `True`
    // there is how the pre-fix code left a half-done fan-out looking blocked.
    let awaiting = wait_condition(&restores, restore, "AwaitingClaim", "False")
        .await
        .expect("AwaitingClaim must flip False once a PVC claims the Restore");
    assert_eq!(
        awaiting.get("reason").and_then(|r| r.as_str()),
        Some("ClaimsObserved"),
        "{awaiting:#}"
    );

    populated.cleanup(&client).await;
}

/// **Test 2 — direct `target.pvc` against a selector policy.** The same
/// cross-volume hazard by a different route: without an override the restore
/// must derive the path from the TARGET's name, and with
/// `fromPolicy.sourcePath` pinned it must read exactly that member.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test) + CSI snapshot stack"]
async fn a_direct_target_derives_its_member_path_and_honors_the_override() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    if !csi_class_present_or_skip(&client, CSI_STORAGE_CLASS).await {
        return;
    }
    seed_two_member_backups(&client).await;

    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let (alpha, alpha_marker) = SOURCES[0];
    let (bravo, bravo_marker) = SOURCES[1];

    // (a) No override: the target's own name selects its own member.
    //     `target.pvc` names the PVC the operator creates, so it is named after
    //     the member it restores.
    let derived = "e2e-popfan-direct";
    let _ = restores.delete(derived, &DeleteParams::default()).await;
    restores
        .create(
            &PostParams::default(),
            &cr(fanout_restore_json(
                derived,
                POLICY,
                None,
                serde_json::json!({ "pvc": {
                    "name": alpha,
                    "storageClassName": CSI_STORAGE_CLASS,
                    "capacity": "64Mi",
                    "accessModes": ["ReadWriteOnce"]
                } }),
            )),
        )
        .await
        .expect("create the derived-path direct Restore");
    wait_phase(&restores, derived, "Completed")
        .await
        .expect("a direct restore against a selector policy must complete");
    assert_marker(
        &client,
        &format!("{derived}-reader"),
        alpha,
        alpha_marker,
        Some(derived),
    )
    .await;

    // (b) With `fromPolicy.sourcePath` pinned to the OTHER member, the same
    //     target comes back holding bravo's bytes — proving the override, not
    //     the target name, is what selected the member.
    let overridden = "e2e-popfan-override";
    let overridden_pvc = "e2e-popfan-override-data";
    let _ = restores.delete(overridden, &DeleteParams::default()).await;
    restores
        .create(
            &PostParams::default(),
            &cr(fanout_restore_json(
                overridden,
                POLICY,
                Some(&format!("/pvc/{bravo}")),
                serde_json::json!({ "pvc": {
                    "name": overridden_pvc,
                    "storageClassName": CSI_STORAGE_CLASS,
                    "capacity": "64Mi",
                    "accessModes": ["ReadWriteOnce"]
                } }),
            )),
        )
        .await
        .expect("create the overridden-path direct Restore");
    wait_phase(&restores, overridden, "Completed")
        .await
        .expect("an explicit fromPolicy.sourcePath must resolve");
    assert_marker(
        &client,
        &format!("{overridden}-reader"),
        overridden_pvc,
        bravo_marker,
        Some(overridden),
    )
    .await;

    let _ = restores.delete(derived, &DeleteParams::default()).await;
    let _ = restores.delete(overridden, &DeleteParams::default()).await;
    // Both target PVCs were created by the OPERATOR (`target.pvc`), so neither
    // carries the selector label. Leaving `alpha` behind would make the next
    // `seed_two_member_backups` adopt an unlabelled volume and fan out to ONE
    // member instead of two — `drop_csi_pvc` there also covers it, but a test
    // that cleans up its own objects does not depend on that.
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    for pvc in [alpha, overridden_pvc] {
        let _ = pvcs.delete(pvc, &DeleteParams::default()).await;
    }
}
