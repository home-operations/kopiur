//! An apiserver flap: the controller survives the outage and converges the fleet.

use super::*;

/// How many times the apiserver is killed, and the gap between kills — long
/// enough for the static pod to be mid-restart (a half-alive control plane),
/// short enough that the flap looks like the incident's OOM loop.
const KILLS: u32 = 3;

const KILL_GAP: Duration = Duration::from_secs(20);

/// Fleet size seeded before the flap so the recovery re-list + referent
/// fan-out actually exercises the storm path (policy → schedule mappers).
const FLEET: usize = 60;

fn repository_json(name: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo", "volume": { "pvc": { "name": consts::PVC_REPO } } } },
            "encryption": { "passwordSecretRef": { "name": "kopia-creds", "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true }
        }
    })
}

fn policy_json(name: &str, repo: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": repo },
            "sources": [ { "pvc": { "name": consts::PVC_SRC } } ],
            "copyMethod": "Direct",
            "retention": { "keepLatest": 5 }
        }
    })
}

/// A schedule that never fires during the test (yearly cron, no runOnCreate):
/// the fleet exists to feed the watch fan-out + re-list volume, not to launch
/// sixty backups.
fn schedule_json(name: &str, policy: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "policyRef": { "name": policy },
            "schedule": { "cron": "0 0 1 1 *" }
        }
    })
}

fn snapshot_json(name: &str, policy: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": { "policyRef": { "name": policy }, "deletionPolicy": "Retain" }
    })
}

#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn controller_survives_an_apiserver_flap_and_converges() {
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("provision filesystem fixtures");
    let client = world.client();

    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let leases: Api<Lease> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // -- healthy baseline ---------------------------------------------------
    repos
        .create(&PostParams::default(), &cr(repository_json("flap-repo")))
        .await
        .expect("create Repository");
    wait_phase(&repos, "flap-repo", "Ready")
        .await
        .expect("Repository must reach Ready before the flap");

    // Seed the fleet so the post-flap re-list + policy→schedule fan-out has
    // real volume (the storm path the incident amplified).
    for i in 0..FLEET {
        let p = format!("flap-pol-{i}");
        policies
            .create(&PostParams::default(), &cr(policy_json(&p, "flap-repo")))
            .await
            .expect("create fleet SnapshotPolicy");
        schedules
            .create(
                &PostParams::default(),
                &cr(schedule_json(&format!("flap-sched-{i}"), &p)),
            )
            .await
            .expect("create fleet SnapshotSchedule");
    }

    let baseline_transitions = lease_transitions(&leases)
        .await
        .expect("read baseline lease transitions");
    let baseline = controller_pod(&pods)
        .await
        .expect("list controller pods")
        .expect("a controller pod exists");
    eprintln!(
        "[flap] baseline: pod={} restarts={} lease_transitions={baseline_transitions}",
        baseline.0, baseline.1
    );

    // -- the flap -------------------------------------------------------------
    flap_apiserver(KILLS, KILL_GAP)
        .await
        .expect("flap the kind apiserver");

    // The apiserver comes back (kubelet restarts the static pod); wait_until
    // tolerates the dead-window polls. Require SUSTAINED health — several
    // consecutive successful probes — not one lucky answer: a restarting
    // apiserver serves a request and drops the next ("tls handshake eof"),
    // and the assertions below must run against a stable control plane.
    let consecutive_ok = std::sync::atomic::AtomicU32::new(0);
    wait_until(
        "apiserver stably answering after the flap",
        default_timeout(),
        poll_interval(),
        || async {
            use std::sync::atomic::Ordering;
            match client.apiserver_version().await {
                Ok(_) => {
                    let n = consecutive_ok.fetch_add(1, Ordering::Relaxed) + 1;
                    Ok((n >= 5).then_some(()))
                }
                Err(e) => {
                    consecutive_ok.store(0, Ordering::Relaxed);
                    Err(e)
                }
            }
        },
    )
    .await
    .expect("apiserver must recover to sustained health");

    // -- survival assertions --------------------------------------------------
    // (a) The controller pod is Running with a bounded restart count. Restarts
    // are LEGAL here — leader election abdicates by design after >10s without
    // a renew — but the incident signature was a runaway loop (transitions=80),
    // so the bound is what matters: at most ~one abdication per kill + one for
    // luck, and Running at the end.
    let max_restart_delta = (KILLS as i32) + 1;
    let (pod_name, _) = wait_until(
        "controller pod Running with bounded restarts",
        default_timeout(),
        poll_interval(),
        || async {
            let Some((name, restarts)) = controller_pod(&pods).await? else {
                return Ok(None);
            };
            let delta = if name == baseline.0 {
                restarts - baseline.1
            } else {
                // The pod was replaced (eviction/redeploy): all its restarts
                // are post-flap.
                restarts
            };
            assert!(
                delta <= max_restart_delta,
                "controller restarted {delta} times for {KILLS} apiserver kills (max \
                 {max_restart_delta}) — crash-loop regression"
            );
            let running = pods
                .get(&name)
                .await?
                .status
                .and_then(|s| s.phase)
                .is_some_and(|p| p == "Running");
            Ok(running.then_some((name, restarts)))
        },
    )
    .await
    .expect("controller pod must be Running after the flap");

    // (b) NO fd exhaustion, current or previous container instance. The log
    // fetch retries through residual blips and requires a non-empty current
    // log — an unreadable log must fail the test, not vacuously pass it.
    let logs = controller_logs(&pods, &pod_name)
        .await
        .expect("controller logs must be readable after recovery");
    assert!(
        !logs.contains("Too many open files"),
        "controller hit fd exhaustion (EMFILE) during the apiserver flap"
    );

    // (c) Lease churn stays bounded: one takeover per abdication, not the
    // incident's runaway counter. Read through wait_until — a residual blip
    // on this one GET must not fail the scenario.
    let transitions = wait_until(
        "post-flap lease transitions readable",
        default_timeout(),
        poll_interval(),
        || async { lease_transitions(&leases).await.map(Some) },
    )
    .await
    .expect("read post-flap lease transitions");
    let delta = transitions - baseline_transitions;
    assert!(
        delta <= (KILLS as i32) * 2 + 1,
        "lease changed hands {delta} times for {KILLS} kills — leadership churn regression \
         (baseline {baseline_transitions}, now {transitions})"
    );

    // (d0) The Repository self-heals. A bootstrap Job that straddles the
    // outage fails WITHOUT a result (its result-ConfigMap write hits the dead
    // apiserver; the Job then dies by backoff or by its deadline); the
    // reconciler must recycle that verdict-less Job and retry — never park the
    // repo at terminal `Failed` until the Job's TTL reap. Since #414 a
    // deadline-killed Job on this (bootstrapped, below-threshold) repo routes
    // through the outage sensor's StayReady arm — which also recycles the Job
    // and, below the failure threshold, keeps the phase `Ready` — while a
    // backoff-killed one keeps the plain recycle route; both self-heal.
    // Regression: the first CI run left flap-repo Failed for 7+ minutes and
    // (d) below timed out.
    wait_phase(&repos, "flap-repo", "Ready")
        .await
        .expect("flap-repo must self-heal to Ready after the outage");

    // (d) The operator actually WORKS after recovery: a fresh backup runs to
    // Succeeded with a real kopia snapshot id — the assertion that would hang
    // forever on a controller that survived but stopped reconciling.
    // Create through a blip-tolerant retry; a 409 means an earlier attempt
    // landed before its response was lost — success.
    wait_until(
        "post-flap Snapshot created",
        default_timeout(),
        poll_interval(),
        || async {
            match backups
                .create(
                    &PostParams::default(),
                    &cr(snapshot_json("flap-proof", "flap-pol-0")),
                )
                .await
            {
                Ok(_) => Ok(Some(())),
                Err(kube::Error::Api(e)) if e.code == 409 => Ok(Some(())),
                Err(e) => Err(e),
            }
        },
    )
    .await
    .expect("create post-flap Snapshot");
    wait_phase(&backups, "flap-proof", "Succeeded")
        .await
        .expect("post-flap Snapshot must reach Succeeded");
    let proof = backups
        .get("flap-proof")
        .await
        .expect("get post-flap Snapshot");
    let snap_id = serde_json::to_value(&proof)
        .ok()
        .and_then(|v| {
            v.pointer("/status/snapshot/kopiaSnapshotID")
                .and_then(|s| s.as_str().map(String::from))
        })
        .unwrap_or_default();
    assert!(
        !snap_id.is_empty(),
        "post-flap Snapshot Succeeded but carries no kopiaSnapshotID"
    );
    eprintln!("[flap] converged: post-flap backup {snap_id}; restarts+transitions bounded");
}
