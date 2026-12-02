//! Scenario 2: an adoption opt-out leaves the history discovered.

use super::*;

// --- Scenario 2: the adoption opt-out keeps matching rows discovered --------------

const S2_SUBPATH: &str = "adopt-ignore";

/// With `catalog.adoption: Ignore` on the repository, a discovered snapshot whose
/// identity matches a live policy is LEFT ALONE: after the same delete→recreate flow
/// it re-materializes as a `discovered` row and STAYS discovered — no adopted rows,
/// no repeated on-demand scan-request stamping (the annotation is never stamped by an
/// inert adoption pass), and the policy's `status.adoption` records no adoptions.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn adoption_opt_out_stays_discovered() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client: Client = world.client().clone();
    ensure_repo(&client, S2_SUBPATH).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const REPO: &str = "e2e-adopt-ignore-repo";
    const POLICY: &str = "e2e-adopt-ignore-pol";
    const SNAP: &str = "e2e-adopt-ignore-1";

    // The opt-out lives on the repository (`catalog.adoption: Ignore`); a fast refresh
    // so rediscovery is prompt; maintenance off.
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                REPO,
                S2_SUBPATH,
                serde_json::json!({
                    "maintenance": { "enabled": false },
                    "catalog": { "adoption": "Ignore", "periodicRefresh": true, "refreshInterval": "30s" }
                }),
            )),
        )
        .await
        .expect("create Repository with catalog.adoption: Ignore");
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("Repository should reach Ready");

    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                POLICY,
                "Repository",
                REPO,
                serde_json::json!({ "defaultDeletionPolicy": "Delete", "retention": { "keepLatest": 20 } }),
            )),
        )
        .await
        .expect("create SnapshotPolicy");

    // One matching snapshot, then delete the policy → the CR cascades (Retain) →
    // kopia retained → rediscovered.
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                SNAP,
                POLICY,
                serde_json::json!({ "deletionPolicy": "Delete" }),
            )),
        )
        .await
        .expect("create Snapshot");
    wait_phase(&backups, SNAP, "Succeeded")
        .await
        .expect("Snapshot should Succeed");
    let policy_identity = row_identity(&backups.get(SNAP).await.expect("get Snapshot"));

    policies
        .delete(POLICY, &DeleteParams::default())
        .await
        .expect("delete the SnapshotPolicy");
    wait_until(
        "the policy + its config-labeled CR drain",
        Duration::from_secs(240),
        poll_interval(),
        || async {
            let children = config_labeled(&client, E2E_NAMESPACE, POLICY).await;
            let gone = policies.get_opt(POLICY).await?.is_none();
            Ok((children.is_empty() && gone).then_some(()))
        },
    )
    .await
    .expect("the policy and its config-labeled CR must drain");

    let repo_uid = repos
        .get(REPO)
        .await
        .expect("get Repository")
        .uid()
        .expect("Repository uid");

    // Recreate the policy with the SAME identity. With repo `adoption: Ignore` and no
    // per-policy override, the effective adoption is Ignore → the pass is inert.
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                POLICY,
                "Repository",
                REPO,
                serde_json::json!({ "defaultDeletionPolicy": "Delete", "retention": { "keepLatest": 20 } }),
            )),
        )
        .await
        .expect("recreate the SnapshotPolicy");

    // The matching snapshot re-materializes as a discovered row (via periodicRefresh).
    wait_until(
        "the matching snapshot re-materializes as a discovered row",
        default_timeout(),
        poll_interval(),
        || {
            let client = client.clone();
            let repo_uid = repo_uid.clone();
            let policy_identity = policy_identity.clone();
            async move {
                let rows = discovered_rows(&client, E2E_NAMESPACE, &repo_uid)
                    .await
                    .unwrap_or_default();
                Ok(rows
                    .iter()
                    .any(|r| row_identity(r) == policy_identity)
                    .then_some(()))
            }
        },
    )
    .await
    .expect("the retained snapshot must re-materialize as a discovered row");

    // Settle window: for ~60s the matching row STAYS discovered — never adopted, no
    // adopted rows appear, the scan-request annotation is never stamped, and
    // status.adoption records no adoptions. Poll the invariants throughout.
    let settle_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        // No adopted rows for this repo, ever.
        let adopted: Vec<Snapshot> = {
            let api: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
            api.list(&ListParams::default().labels(&format!(
                "{ORIGIN_LABEL}=adopted,{REPOSITORY_UID_LABEL}={repo_uid}"
            )))
            .await
            .map(|l| l.items)
            .unwrap_or_default()
        };
        assert!(
            adopted.is_empty(),
            "adoption is opted OUT — no `origin: adopted` rows may ever appear: {:?}",
            adopted.iter().map(|a| a.name_any()).collect::<Vec<_>>()
        );
        // The matching row is still present AND still discovered.
        let disc = discovered_rows(&client, E2E_NAMESPACE, &repo_uid)
            .await
            .unwrap_or_default();
        assert!(
            disc.iter().any(|r| row_identity(r) == policy_identity),
            "the matching row must STAY a discovered row under the opt-out"
        );
        // The adoption pass never stamps an on-demand scan request in Ignore mode.
        assert!(
            scan_requested_annotation(&repos, REPO).await.is_none(),
            "an Ignore-mode adoption pass must NOT stamp `catalog-scan-requested-at`"
        );
        if Instant::now() >= settle_deadline {
            break;
        }
        tokio::time::sleep(poll_interval()).await;
    }

    // status.adoption records no adoptions (never written by an inert pass).
    let s = status_json(&policies, POLICY).await;
    assert!(
        s.pointer("/adoption/lastAdoptedCount")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            == 0,
        "status.adoption must record no adoptions under the opt-out; got {s}"
    );

    // Cleanup.
    for r in discovered_rows(&client, E2E_NAMESPACE, &repo_uid)
        .await
        .unwrap_or_default()
    {
        let _ = backups
            .delete(&r.name_any(), &DeleteParams::default())
            .await;
    }
    let _ = policies.delete(POLICY, &DeleteParams::default()).await;
    let _ = repos.delete(REPO, &DeleteParams::default()).await;
}
