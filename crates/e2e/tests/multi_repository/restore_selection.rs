//! Restoring from a multi-repository policy requires choosing a repository.

use super::*;

/// `fromPolicy` restore against a multi-repo policy: fail-closed without a
/// selection, complete against the SELECTED member's own manifest, and refuse a
/// non-member — the N repositories are independent captures that can diverge,
/// so the operator must never guess.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn multi_repository_restore_from_policy_requires_selection() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    const REPO_A: &str = "e2e-mr-rest-a";
    const REPO_B: &str = "e2e-mr-rest-b";
    const POLICY: &str = "e2e-mr-rest-pol";

    ensure_ready_repo(&client, REPO_A, "mrepo-rest-a").await;
    ensure_ready_repo(&client, REPO_B, "mrepo-rest-b").await;
    ensure_multi_policy(&client, POLICY, REPO_A, REPO_B, serde_json::json!({})).await;

    // Seed one pinned child per repository; the two manifests are the
    // discriminator for the positive restore below.
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    for (name, repo) in [("e2e-mr-rest-sa", REPO_A), ("e2e-mr-rest-sb", REPO_B)] {
        create_idempotent(
            &backups,
            &pinned_snapshot_json(name, POLICY, repo, serde_json::json!({})),
            "create pinned seed Snapshot",
        )
        .await;
        wait_phase(&backups, name, "Succeeded")
            .await
            .unwrap_or_else(|e| panic!("seed Snapshot {name} should Succeed: {e}"));
    }
    let sb_id = snapshot_kopia_id(&backups.get("e2e-mr-rest-sb").await.expect("get sb"));
    assert!(!sb_id.is_empty(), "seed B must own a kopia id");

    let restore_json = |name: &str, repository: Option<serde_json::Value>| {
        let mut spec = serde_json::json!({
            "source": { "fromPolicy": { "name": POLICY } },
            "target": { "pvc": {
                "name": format!("{name}-dst"), "capacity": "1Gi",
                "accessModes": ["ReadWriteOnce"]
            } }
        });
        if let Some(r) = repository {
            spec["repository"] = r;
        }
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Restore",
            "metadata": { "name": name, "namespace": E2E_NAMESPACE },
            "spec": spec
        })
    };
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // (a) No selection ⇒ webhook-refused, and the denial LISTS the members so
    // the fix is copy-pasteable.
    let err = restores
        .create(
            &PostParams::default(),
            &cr(restore_json("e2e-mr-rest-none", None)),
        )
        .await
        .expect_err(
            "a fromPolicy restore against a multi-repo policy must fail without a selection",
        );
    assert_admission_denied(
        &err,
        "set restore spec.repository to one of",
        "fromPolicy restore without spec.repository",
    );
    let msg = err.to_string();
    assert!(
        msg.contains(REPO_A) && msg.contains(REPO_B),
        "the refusal must list the selectable repositories; got: {msg}"
    );

    // (b) A non-member selection ⇒ refused (the typo guard).
    let err = restores
        .create(
            &PostParams::default(),
            &cr(restore_json(
                "e2e-mr-rest-ghost",
                Some(serde_json::json!({ "kind": "Repository", "name": "e2e-mr-rest-nope" })),
            )),
        )
        .await
        .expect_err("a non-member spec.repository must be refused");
    assert_admission_denied(
        &err,
        "is not a repository of SnapshotPolicy",
        "fromPolicy restore with a non-member repository",
    );

    // (c) Selecting member B ⇒ Completed, restoring B's OWN capture: the
    // resolution pins exactly B's manifest (A's would be the newest-overall
    // trap if selection were ignored).
    const RESTORE_B: &str = "e2e-mr-rest-b-sel";
    create_idempotent(
        &restores,
        &cr(restore_json(
            RESTORE_B,
            Some(serde_json::json!({ "kind": "Repository", "name": REPO_B })),
        )),
        "create member-selected fromPolicy Restore",
    )
    .await;
    wait_phase(&restores, RESTORE_B, "Completed")
        .await
        .expect("the member-selected restore must Complete");
    let s = status_json(&restores, RESTORE_B).await;
    assert_eq!(
        s.pointer("/resolved/kopiaSnapshotID")
            .and_then(|v| v.as_str()),
        Some(sb_id.as_str()),
        "the restore must resolve the SELECTED member's manifest (repository B's), \
         status: {s}"
    );
    let _ = restores.delete(RESTORE_B, &DeleteParams::default()).await;
}
