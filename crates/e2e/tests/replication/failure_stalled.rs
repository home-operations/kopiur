//! A failed replication run reports `Stalled`, and keeps reporting it (#871).

use super::*;

use kopiur_e2e::apply::{Fixture, apply_all};
use kopiur_e2e::builders;

/// PV + PVC over the harness's root-owned `0555` `/kopiur-e2e/ro-repo`
/// (seeded by `node-seed`): the replication mover (uid 65532) cannot write
/// there, so every `sync-to` fails deterministically and fast.
const RO_DEST_PV: &str = "kopiur-e2e-repl-ro-dst";
const RO_DEST_PVC: &str = "e2e-repl-ro-dst";
const NAME: &str = "e2e-repl-stalled";

/// Regression for the #871 final-review I1/I2 fix: the mover's terminal status
/// PATCH sent a ONE-element `conditions` array, which REPLACED the live array —
/// so `Ready=False/ReplicationFailed` landed but the controller's `Stalled=True`
/// was silently dropped, and GitOps tools waiting on `Stalled` never saw the
/// failure.
///
/// A replication into an unwritable destination fails every run. After a
/// requested run (`run-requested`) is answered `Failed`, the CR must carry
/// `Ready=False/ReplicationFailed` AND `Stalled=True` with
/// `observedGeneration == generation` — and still carry them after a later
/// full controller pass (witnessed by a generation bump, not a sleep).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn replication_failure_reports_stalled() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    // The same read-only source seed `on_demand.rs` uses (idempotent).
    ensure_seed(
        &client,
        "e2e-repl-run-src",
        "e2e-repl-run-policy",
        "e2e-repl-run-seed",
        "repl-run-src",
    )
    .await;
    let fixtures: Vec<Fixture> = vec![
        builders::hostpath_pv(RO_DEST_PV, consts::HOSTPATH_RO_REPO, "1Gi").into(),
        builders::static_pvc(E2E_NAMESPACE, RO_DEST_PVC, RO_DEST_PV, "1Gi").into(),
    ];
    apply_all(&client, &fixtures)
        .await
        .expect("read-only destination PV/PVC");

    let repls: Api<RepositoryReplication> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repls.delete(NAME, &DeleteParams::default()).await;
    wait_gone(&repls).await;

    // Panic-safe: the body runs as a task, the CR is removed either way, and a
    // body panic is resumed after cleanup (a cleanup error never replaces it).
    let outcome = tokio::spawn(stalled_body(repls.clone())).await;
    let _ = repls.delete(NAME, &DeleteParams::default()).await;
    wait_gone(&repls).await;
    if let Err(e) = outcome {
        match e.try_into_panic() {
            Ok(payload) => std::panic::resume_unwind(payload),
            Err(e) => panic!("replication_failure_reports_stalled was cancelled: {e}"),
        }
    }
}

/// Wait (bounded, never panicking) until the replication CR is gone.
async fn wait_gone(repls: &Api<RepositoryReplication>) {
    let gone = wait_until(
        &format!("{NAME} deleted"),
        default_timeout(),
        poll_interval(),
        || async { Ok(repls.get_opt(NAME).await?.is_none().then_some(())) },
    )
    .await;
    if let Err(e) = gone {
        eprintln!("[replication] cleanup of {NAME} did not finish: {e}");
    }
}

/// `Ready=False/ReplicationFailed`, `Stalled=True` and
/// `observedGeneration == generation` in `s` (the CR's status), at `generation`.
fn stalled_at(s: &serde_json::Value, generation: i64) -> bool {
    let cond = |t: &str, f: &str| condition_field(s, t, f);
    cond("Ready", "status").as_deref() == Some("False")
        && cond("Ready", "reason").as_deref() == Some("ReplicationFailed")
        && cond("Stalled", "status").as_deref() == Some("True")
        && s.get("observedGeneration").and_then(|g| g.as_i64()) == Some(generation)
}

async fn stalled_body(repls: Api<RepositoryReplication>) {
    let created = repls
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "RepositoryReplication",
                "metadata": { "name": NAME, "namespace": E2E_NAMESPACE },
                "spec": {
                    "sourceRef": { "kind": "Repository", "name": "e2e-repl-run-src" },
                    "destination": { "filesystem": {
                        "path": "/repo-dst",
                        "volume": { "pvc": { "name": RO_DEST_PVC } }
                    } },
                    // Yearly: the only runs are the initial catch-up and the
                    // one this test requests.
                    "schedule": { "cron": "0 5 1 1 *" }
                }
            })),
        )
        .await
        .expect("create RepositoryReplication into a read-only destination");
    let generation = created.metadata.generation.expect("generation");

    let requested_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    repls
        .patch(
            NAME,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "metadata": { "annotations": {
                    kopiur_api::consts::RUN_REQUESTED_ANNOTATION: requested_at
                } }
            })),
        )
        .await
        .expect("request a run");

    // The requested run is answered Failed (the mover could not write).
    let manual = wait_until(
        "status.manualRun answers the request Failed",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repls, NAME).await;
            Ok(s.get("manualRun")
                .filter(|m| {
                    m.get("requestedAt").and_then(|r| r.as_str()) == Some(requested_at.as_str())
                        && matches!(
                            m.get("phase").and_then(|p| p.as_str()),
                            Some("Succeeded" | "Failed")
                        )
                })
                .cloned())
        },
    )
    .await
    .expect("the requested run should reach a terminal phase");
    assert_eq!(
        manual.get("phase").and_then(|p| p.as_str()),
        Some("Failed"),
        "a sync into a read-only destination must fail; got {manual}"
    );

    // Ready=False/ReplicationFailed AND Stalled=True, at the current generation.
    let s = wait_until(
        "Ready=False/ReplicationFailed + Stalled=True",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repls, NAME).await;
            Ok(stalled_at(&s, generation).then_some(s))
        },
    )
    .await
    .unwrap_or_else(|e| panic!("a failed run must report Stalled (I1/I2): {e}"));
    assert_eq!(
        s.get("phase").and_then(|p| p.as_str()),
        Some("Failed"),
        "status.phase: {s}"
    );

    // A later controller pass keeps it: bump the generation with a harmless
    // edit (the copy parallelism of the next sync) and require the status the
    // controller writes for THAT generation to still be Stalled.
    let bumped = repls
        .patch(
            NAME,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({ "spec": { "sync": { "parallel": 2 } } })),
        )
        .await
        .expect("bump the replication's generation");
    let generation = bumped.metadata.generation.expect("generation");
    let s = wait_until(
        &format!("observedGeneration == {generation}"),
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repls, NAME).await;
            Ok(
                (s.get("observedGeneration").and_then(|g| g.as_i64()) == Some(generation))
                    .then_some(s),
            )
        },
    )
    .await
    .expect("the controller should observe the bumped generation");
    assert!(
        stalled_at(&s, generation),
        "the failure must stay Ready=False/ReplicationFailed + Stalled=True across a later \
         controller pass; got {s}"
    );
}
