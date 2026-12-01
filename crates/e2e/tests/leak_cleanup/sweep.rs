//! The orphan sweep: it reaps leftover work-spec ConfigMaps and legacy projected Secrets,
//! never a live run's.

use super::*;

// ---------------------------------------------------------------------------
// 5. Orphan sweep: a work-spec ConfigMap with no Job is reaped; one with a
//    live Job survives.
// ---------------------------------------------------------------------------

/// The upgrade/backfill path: ConfigMaps left behind by pre-fix operator
/// versions (their Jobs long TTL-reaped) are invisible to the transition reap —
/// the periodic sweep must delete them, and ONLY them. The harness runs the
/// sweep fast (`KOPIUR_WORK_SPEC_SWEEP_*` in deploy/e2e/values.yaml).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn sweep_reaps_orphaned_work_spec_cm_but_not_a_live_runs() {
    let Some(world) = World::connect().await else {
        return;
    };
    let client = world.client().clone();
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let cms: Api<ConfigMap> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let managed = serde_json::json!({ "app.kubernetes.io/managed-by": "kopiur" });

    // The orphan: kopiur-managed, work-spec-keyed, NO same-named Job — exactly
    // what a pre-fix operator left behind after the Job's TTL.
    let orphan = serde_json::json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": { "name": "e2e-sweep-orphan", "namespace": E2E_NAMESPACE, "labels": managed },
        "data": { "work-spec.json": "{}" }
    });
    let _ = cms.create(&PostParams::default(), &cr(orphan)).await;

    // The control: same shape but with a live same-named Job — a "running
    // mover" the sweep must never touch.
    let control_cm = serde_json::json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": { "name": "e2e-sweep-live", "namespace": E2E_NAMESPACE, "labels": managed },
        "data": { "work-spec.json": "{}" }
    });
    let _ = cms.create(&PostParams::default(), &cr(control_cm)).await;
    let control_job = serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": { "name": "e2e-sweep-live", "namespace": E2E_NAMESPACE, "labels": managed },
        "spec": {
            "template": {
                "spec": {
                    "restartPolicy": "Never",
                    "containers": [{
                        "name": "sleep",
                        "image": consts::BUSYBOX_IMAGE,
                        "command": ["sh", "-c", "sleep 600"]
                    }]
                }
            }
        }
    });
    let _ = jobs.create(&PostParams::default(), &cr(control_job)).await;

    // The sweep (fast harness cadence) reaps the orphan once it ages past the
    // harness min-age.
    wait_until(
        "orphaned work-spec ConfigMap swept",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(cms
                .get_opt("e2e-sweep-orphan")
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the sweep must delete an aged work-spec ConfigMap with no Job");

    // The control survived that same sweep pass (it was as old as the orphan).
    assert!(
        cms.get_opt("e2e-sweep-live")
            .await
            .expect("get control ConfigMap")
            .is_some(),
        "the sweep deleted a work-spec ConfigMap whose Job is still live"
    );

    // Cleanup.
    let _ = jobs
        .delete("e2e-sweep-live", &DeleteParams::background())
        .await;
    let _ = cms.delete("e2e-sweep-live", &DeleteParams::default()).await;
}

// ---------------------------------------------------------------------------
// 6. Legacy projected-Secret sweep (#231): a per-run projected credential copy
//    with no Job is reaped; a stable-marked copy and a live run's copy survive.
// ---------------------------------------------------------------------------

/// The upgrade/backfill path for credential projection: versions ≤ 0.7.1 named
/// projected copies after each mover run, leaking one Secret per run. The same
/// periodic sweep (fast harness cadence, `KOPIUR_WORK_SPEC_SWEEP_*`) must reap
/// exactly the marker-less, Job-less, aged copies — and nothing else. The
/// harness enables `features.credentialProjection.enabled`, which now grants
/// the `secrets` delete verb the sweep needs.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn sweep_reaps_legacy_projected_secret_but_not_stable_or_live_copies() {
    let Some(world) = World::connect().await else {
        return;
    };
    let client = world.client().clone();
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let secrets: Api<Secret> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // The legacy shape a pre-#231 operator left behind: managed-by +
    // component=credentials labels, projected-from annotation, NO scope marker,
    // per-run name whose Job is long TTL-reaped.
    let legacy_labels = serde_json::json!({
        "app.kubernetes.io/managed-by": "kopiur",
        "app.kubernetes.io/component": "credentials"
    });
    // The creds kernels refuse to reap anything younger than
    // `sweep::CREDS_MIN_AGE_FLOOR_SECS` (15m), a HARD floor that deliberately
    // overrides the harness's 30s `KOPIUR_WORK_SPEC_SWEEP_MIN_AGE_SECS` — it exists so
    // an admin who zeroes that shared knob cannot hand the creds kernels a zero-width
    // guard on the project→create-Job window. A fixture created just now can therefore
    // never age into eligibility inside `default_timeout()` (420s), so stamp
    // `projected-at` in the past instead: `sweep::creds_age_secs` prefers that
    // annotation over `creationTimestamp` (which the apiserver owns and we cannot
    // backdate). An hour is comfortably past the floor.
    //
    // Every fixture below carries the SAME backdated stamp, so the two controls are a
    // real control: they survive the pass that reaps the orphan because of the marker
    // and the in-use guard, not merely because they were too young to be considered.
    let projected_at = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let projected_from = serde_json::json!({
        "kopiur.home-operations.com/projected-from": "kopiur-e2e/repo-pw",
        "kopiur.home-operations.com/projected-at": projected_at,
    });
    let orphan = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": "e2e-sweep-legacy-q-1751831000-creds-0", "namespace": E2E_NAMESPACE,
            "labels": legacy_labels, "annotations": projected_from
        },
        "stringData": { "KOPIA_PASSWORD": "stale-copy" }
    });
    let _ = secrets.create(&PostParams::default(), &cr(orphan)).await;

    // Control 1: a marker-bearing copy with NO ownerRef — i.e. something wearing our
    // labels that we did not write. Must survive.
    //
    // The marker alone is no longer what saves it. Before #240 the marker meant "never
    // sweep", full stop; now it merely routes a copy to the terminal-creds kernel,
    // which reaps stable copies once their owning Snapshot has finished. What spares
    // THIS one is the fail-closed owner guard: no controller ownerRef to a Snapshot of
    // our API group, so it is not ours to delete. (The reap of a genuine stable copy is
    // exercised end-to-end in `credential_projection.rs`, against a real Snapshot
    // rather than a hand-built fixture.)
    let mut stable_labels = legacy_labels.clone();
    stable_labels["kopiur.home-operations.com/creds-scope"] = serde_json::json!("cr");
    let stable = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": "e2e-sweep-stable-maint-creds-0", "namespace": E2E_NAMESPACE,
            "labels": stable_labels, "annotations": projected_from
        },
        "stringData": { "KOPIA_PASSWORD": "stable-copy" }
    });
    let _ = secrets.create(&PostParams::default(), &cr(stable)).await;

    // Control 2: legacy shape whose copy a LIVE mover Job still loads via
    // envFrom (the sweep's in-use guard reads the kopiur-labeled Jobs' pod
    // templates — the Job must carry the label AND the envFrom reference,
    // like every real mover Job does). Must survive.
    let live = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": "e2e-sweep-lively-creds-0", "namespace": E2E_NAMESPACE,
            "labels": legacy_labels, "annotations": projected_from
        },
        "stringData": { "KOPIA_PASSWORD": "in-use-copy" }
    });
    let _ = secrets.create(&PostParams::default(), &cr(live)).await;
    let live_job = serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": "e2e-sweep-lively", "namespace": E2E_NAMESPACE,
            "labels": { "app.kubernetes.io/managed-by": "kopiur" }
        },
        "spec": {
            "template": {
                "spec": {
                    "restartPolicy": "Never",
                    "containers": [{
                        "name": "sleep",
                        "image": consts::BUSYBOX_IMAGE,
                        "command": ["sh", "-c", "sleep 600"],
                        "envFrom": [{ "secretRef": { "name": "e2e-sweep-lively-creds-0" } }]
                    }]
                }
            }
        }
    });
    let _ = jobs.create(&PostParams::default(), &cr(live_job)).await;

    // The sweep reaps the orphan on its next pass: the backdated `projected-at` above
    // already puts it past the creds floor, so the wait only has to absorb the sweep's
    // fixed 60s first-pass delay after leader election plus the 15s cadence — well
    // inside default_timeout().
    wait_until(
        "legacy projected credential Secret swept",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(secrets
                .get_opt("e2e-sweep-legacy-q-1751831000-creds-0")
                .await?
                .is_none()
                .then_some(()))
        },
    )
    .await
    .expect("the sweep must delete an aged marker-less projected Secret with no Job");

    // Both controls survived the pass that reaped the orphan (same age).
    assert!(
        secrets
            .get_opt("e2e-sweep-stable-maint-creds-0")
            .await
            .expect("get stable control Secret")
            .is_some(),
        "the sweep deleted a marker-labeled Secret that carries no kopiur controller \
         ownerRef — the owner guard is fail-closed: a copy we did not write is not ours \
         to reap, however much it looks like one"
    );
    assert!(
        secrets
            .get_opt("e2e-sweep-lively-creds-0")
            .await
            .expect("get live control Secret")
            .is_some(),
        "the sweep deleted a projected Secret whose mover Job is still live"
    );

    // Cleanup.
    let _ = jobs
        .delete("e2e-sweep-lively", &DeleteParams::background())
        .await;
    let _ = secrets
        .delete("e2e-sweep-lively-creds-0", &DeleteParams::default())
        .await;
    let _ = secrets
        .delete("e2e-sweep-stable-maint-creds-0", &DeleteParams::default())
        .await;
}
