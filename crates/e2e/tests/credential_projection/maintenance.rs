//! Projection for maintenance: enabled without local creds, one stable Secret across runs.

use super::*;

/// A `Maintenance` whose `credentialProjection.enabled = project` decides whether
/// the operator copies the repo's creds into this namespace for the maintenance
/// mover. `quick_cron` schedules the quick tier — pass a far-future cron when only
/// manual runs should drive movers (a deterministic run count).
fn maintenance_json(
    ns: &str,
    name: &str,
    repo: &str,
    project: bool,
    quick_cron: &str,
) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Maintenance",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "repository": { "kind": "ClusterRepository", "name": repo },
            "ownership": { "owner": "kopiur-e2e-proj", "takeoverPolicy": "Force" },
            "schedule": { "quick": { "cron": quick_cron }, "full": { "cron": "0 3 * * 0" } },
            "credentialProjection": { "enabled": project }
        }
    })
}

/// **Maintenance projection.** A `Maintenance` with `credentialProjection.enabled:
/// true` for a shared `ClusterRepository`, in the creds-less projection namespace,
/// gets its credential Secret projected (owned by the Maintenance) so its mover
/// can run `kopia maintenance` — the maintenance path is the one most likely to
/// land in a namespace lacking the Secret.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn projection_enables_maintenance_in_a_namespace_without_creds() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::ProjectionNs])
        .await
        .expect("provision MinIO + projection namespace");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), PROJECTION_NS);

    let crepo = "e2e-proj-maint-crepo";
    let maint = "e2e-proj-maint";

    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(crepo, "kopiur-proj-maint")),
        )
        .await
        .expect("create S3 ClusterRepository");
    wait_phase(&crepos, crepo, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");

    maints
        .create(
            &PostParams::default(),
            &cr(maintenance_json(
                PROJECTION_NS,
                maint,
                crepo,
                true,
                "*/5 * * * *",
            )),
        )
        .await
        .expect("create Maintenance with projection");

    // The maintenance mover runs in the creds-less namespace; the operator mints
    // the mover RBAC and projects the credential Secret (owned by the Maintenance)
    // so the maintenance Job can load it — without projection this path would block
    // on a missing Secret.
    assert_mover_rbac_minted(&client, PROJECTION_NS).await;
    assert_projected_owned_by(&client, PROJECTION_NS, "Maintenance", maint).await;

    let _ = maints.delete(maint, &DeleteParams::default()).await;
    let _ = crepos.delete(crepo, &DeleteParams::default()).await;
}

/// Request a manual maintenance run via the run-requested/run-mode annotations
/// and wait until `status.manualRun` pins THIS request (`requestedAt` equality —
/// the controller keys manual runs by the annotation value) with
/// `phase: Succeeded`.
async fn run_manual_maintenance(maints: &Api<Maintenance>, name: &str) {
    let requested = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let patch = serde_json::json!({ "metadata": { "annotations": {
        kopiur_api::consts::RUN_REQUESTED_ANNOTATION: requested,
        kopiur_api::consts::RUN_MODE_ANNOTATION: "quick",
    }}});
    maints
        .patch(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .expect("annotate Maintenance with a manual run request");
    wait_until(
        &format!("{name} manualRun {requested} Succeeded"),
        default_timeout(),
        poll_interval(),
        || async {
            let status = status_json(maints, name).await;
            let m = status.get("manualRun");
            let done = m
                .and_then(|m| m.get("requestedAt"))
                .and_then(|v| v.as_str())
                == Some(requested.as_str())
                && m.and_then(|m| m.get("phase")).and_then(|v| v.as_str()) == Some("Succeeded");
            Ok(done.then_some(()))
        },
    )
    .await
    .unwrap_or_else(|e| panic!("manual maintenance run {requested} must succeed: {e}"));
}

/// **Stable projected-Secret name across runs (#231 regression guard).** Two manual
/// maintenance runs of ONE projection-enabled `Maintenance` must leave exactly ONE
/// projected Secret, named for the CR (`<maint>-maint-creds-0`) and carrying the
/// stable-scope marker label. Operator versions ≤ 0.7.1 named the copy after each
/// per-run mover Job, so this test observed TWO Secrets there — one per run,
/// accumulating forever under the long-lived CR.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn maintenance_reuses_one_stable_projected_secret_across_runs() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::ProjectionNs])
        .await
        .expect("provision MinIO + projection namespace");
    let client = world.client().clone();
    let crepos: Api<ClusterRepository> = Api::all(client.clone());
    let maints: Api<Maintenance> = Api::namespaced(client.clone(), PROJECTION_NS);
    let secrets: Api<Secret> = Api::namespaced(client.clone(), PROJECTION_NS);

    let crepo = "e2e-proj-stable-crepo";
    let maint = "e2e-proj-stable";

    crepos
        .create(
            &PostParams::default(),
            &cr(s3_cluster_repository_json(crepo, "kopiur-proj-stable")),
        )
        .await
        .expect("create S3 ClusterRepository");
    wait_phase(&crepos, crepo, "Ready")
        .await
        .expect("ClusterRepository should bootstrap to Ready");

    // Far-future quick cron (Jan 1, 03:00): ONLY the manual runs below spawn
    // movers, so the projected-Secret count is deterministic.
    maints
        .create(
            &PostParams::default(),
            &cr(maintenance_json(
                PROJECTION_NS,
                maint,
                crepo,
                true,
                "0 3 1 1 *",
            )),
        )
        .await
        .expect("create Maintenance with projection and a far-future cron");

    // Two sequential manual runs. Each projects/refreshes the credential copy.
    run_manual_maintenance(&maints, maint).await;
    run_manual_maintenance(&maints, maint).await;

    // Exactly ONE projected Secret is controller-owned by this Maintenance —
    // scoped by ownerRef, not namespace-wide (sibling scenarios share the
    // namespace) — named for the CR and carrying the stable-scope marker.
    let owned: Vec<Secret> = secrets
        .list(&Default::default())
        .await
        .expect("list Secrets in the projection namespace")
        .items
        .into_iter()
        .filter(|s| {
            s.metadata.owner_references.as_ref().is_some_and(|os| {
                os.iter().any(|o| {
                    o.kind == "Maintenance" && o.name == maint && o.controller == Some(true)
                })
            })
        })
        .collect();
    let names: Vec<_> = owned
        .iter()
        .map(|s| s.metadata.name.clone().unwrap_or_default())
        .collect();
    assert_eq!(
        names,
        vec![format!("{maint}-maint-creds-0")],
        "two runs must converge on ONE stable projected Secret (pre-#231 versions \
         left one per-run copy each)"
    );
    assert_eq!(
        owned[0]
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get("kopiur.home-operations.com/creds-scope"))
            .map(String::as_str),
        Some("cr"),
        "the stable copy must carry the creds-scope marker (what exempts it from \
         the legacy sweep)"
    );

    let _ = maints.delete(maint, &DeleteParams::default()).await;
    let _ = crepos.delete(crepo, &DeleteParams::default()).await;
}
