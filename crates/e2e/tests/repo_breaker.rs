//! e2e: the repository circuit breaker (#345).
//!
//! The incident this guards: a backend outage (Garage down for hours) while the
//! probe-less operator kept launching scheduled backups produced **53 Failed
//! Snapshot CRs and 23 dead mover Jobs** against one repository. The breaker
//! closes that hole: past `spec.health.probe.failureThreshold` consecutive
//! failed connects (default `onFailure: Degrade`) the repository moves to
//! `Degraded` (`BackendReachable=False`, `Ready=False`), every consumer gate
//! closes (scheduled Snapshots park `Pending`, bounded at one by
//! `concurrencyPolicy: Forbid`), and recovery is automatic: the strict retry
//! loop re-connects on a 120s→600s backoff and ANY successful connect heals the
//! repository back to `Ready`, at which point the pinned stale slot fires its
//! one catch-up backup.
//!
//! ## Outage mechanism — Service-selector break, NOT MinIO scale-down
//!
//! MinIO's `/data` is an `emptyDir`: scaling the Deployment to 0 would WIPE the
//! repository, so recovery could never pass (and a wipe is the `Vanished`
//! escalation path, terminal by design — not the outage arc this file tests).
//! Instead the `minio` Service's selector is patched to a non-matching label
//! (`app: minio-offline`) → endpoints empty → `kopia repository connect` gets
//! connection refused → classifies `RepositoryUnavailable`. Patching the
//! selector back to `app: minio` restores the backend with all data intact.
//!
//! Breaking the selector takes down MinIO for the whole cluster, so this binary
//! OWNS its CI shard (see the shard-ownership convention in
//! `crates/e2e/src/lib.rs`) and both repositories (Degrade-mode + the
//! Alert-mode opt-out) ride the SAME outage window inside ONE test function —
//! two `#[tokio::test]`s would race each other's break/heal.
//!
//! ## Restores ride the same outage (#813)
//!
//! A restore launched into this outage used to fail for good. The restore
//! assertions live in [`RestoreOutage`] and are called at four points of the ONE
//! outage window below, for the same reason the two repositories share it:
//!
//! * **before**: a populator `Restore` fills one PVC, so it is "already used";
//! * **just after the break**, while the repository still reads `Ready`: a
//!   direct `Restore` and a new claim both launch a mover that fails at connect.
//!   Each must go back to `Pending` with `status…retry.attempts >= 1`, never rest
//!   at `Failed`. Two more direct restores prove the off switch
//!   (`onRepositoryUnavailable: Fail`) and the cap (`maxAttempts: 1`);
//! * **while `Degraded`**: a third claim on the already-used populator is held
//!   (`RepositoryNotReady`, no mover Job). This is the exact case in the issue;
//! * **after the heal**: every one of them finishes on its own.
//!
//! The populator steps need a populator-aware CSI class and skip without one
//! (hard-fail under `KOPIUR_E2E_REQUIRE_CSI=1`, which this shard sets).
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

mod common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Service};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client, ResourceExt};

use common::cr;
use kopiur_api::{Repository, Restore, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, scrape_controller_metrics,
    wait_until,
};

const REPO: &str = "e2e-breaker-repo";
const ALERT_REPO: &str = "e2e-breaker-alert";
const POLICY: &str = "e2e-breaker-pol";
const SCHEDULE: &str = "e2e-breaker-sched";

/// The label a `SnapshotSchedule` stamps on every Snapshot it produces (and the
/// backup mover Jobs inherit via the Snapshot's `run_labels`). A wire-contract
/// literal, same as `common::WORK_SPEC_ENV`: a rename in the controller must
/// fail this suite.
const SCHEDULE_LABEL: &str = "kopiur.home-operations.com/schedule";

/// How long past the breaker OPEN the scenario keeps observing that no new
/// backup work is attempted: ~2.5 every-minute schedule slots.
const OPEN_HOLD: Duration = Duration::from_secs(150);

/// Budget for the repository healing back to `Ready` after the selector is
/// restored. Deliberately LONGER than `default_timeout()`: recovery rides the
/// strict retry loop, whose launch-side holdoff backs off exponentially from
/// 120s toward the 1800s cap per consecutive failure
/// (`health::strict_retry_backoff`, curve 120→240→480→960→1800 since #415).
/// This scenario's outage window (trip at `failureThreshold: 2`, then
/// `OPEN_HOLD` ≈ 150s of observation) lets the streak reach at most ~4 before
/// the heal, so a heal landing just after a failed retry can legitimately wait
/// up to backoff(3) = 960s before the next (successful) connect even launches
/// — plus Job schedule/run time and a watch-reconnect margin. Reaching the
/// 1800s rung would need ≥ 840s of post-open outage, which this scenario
/// cannot produce.
const RECOVERY_TIMEOUT: Duration = Duration::from_secs(1500);

/// An S3 `Repository` on `bucket` with a fast probe cadence (`interval: 30s`,
/// `failureThreshold: 2`) so the breaker trips within the e2e budget. The
/// Degrade-mode repo leaves `onFailure` absent to prove the DEFAULT is the
/// breaker; the Alert-mode repo passes `Some("Alert")` for the opt-out.
fn breaker_repository_json(
    name: &str,
    bucket: &str,
    on_failure: Option<&str>,
) -> serde_json::Value {
    let mut probe = serde_json::json!({
        "enabled": true,
        "interval": "30s",
        "failureThreshold": 2,
    });
    if let Some(mode) = on_failure {
        probe["onFailure"] = serde_json::json!(mode);
    }
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "s3": {
                "bucket": bucket,
                "endpoint": consts::MINIO_ENDPOINT,
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": consts::SECRET_S3_CREDS, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": {
                "passwordSecretRef": { "name": consts::SECRET_S3_CREDS, "key": "KOPIA_PASSWORD" }
            },
            "create": { "enabled": true },
            // The managed Maintenance would only add unrelated Jobs to count.
            "maintenance": { "enabled": false },
            "health": { "probe": probe }
        }
    })
}

fn status_value(repo: &Repository) -> serde_json::Value {
    serde_json::to_value(repo)
        .ok()
        .and_then(|v| v.get("status").cloned())
        .unwrap_or_default()
}

fn condition(status: &serde_json::Value, type_: &str, field: &str) -> Option<String> {
    status
        .get("conditions")?
        .as_array()?
        .iter()
        .find(|c| c.get("type").and_then(|t| t.as_str()) == Some(type_))
        .and_then(|c| c.get(field).and_then(|s| s.as_str()))
        .map(str::to_string)
}

/// Point the `minio` Service's selector at `app` via a merge patch. `"minio"`
/// matches the Deployment's pod label (endpoints populated); anything else
/// empties the endpoints — the outage.
async fn set_minio_selector(client: &Client, app: &str) -> anyhow::Result<()> {
    let services: Api<Service> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    services
        .patch(
            "minio",
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({ "spec": { "selector": { "app": app } } })),
        )
        .await?;
    eprintln!("[repo_breaker] minio Service selector → app={app}");
    Ok(())
}

/// Phase population of the schedule's produced Snapshots (listed by the
/// schedule label, so manual/discovered rows never skew the counts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PhaseCounts {
    succeeded: usize,
    failed: usize,
    /// Anything not yet terminal (Pending/Running/…): the Forbid bound applies here.
    nonterminal: usize,
}

/// Returns `kube::Error` (not `anyhow`) so it composes directly into
/// `wait_until` closures.
async fn phase_counts(backups: &Api<Snapshot>) -> Result<PhaseCounts, kube::Error> {
    let lp = ListParams::default().labels(&format!("{SCHEDULE_LABEL}={SCHEDULE}"));
    let list = backups.list(&lp).await?;
    let mut counts = PhaseCounts {
        succeeded: 0,
        failed: 0,
        nonterminal: 0,
    };
    for b in &list.items {
        let phase = serde_json::to_value(b)
            .ok()
            .and_then(|v| {
                v.pointer("/status/phase")
                    .and_then(|p| p.as_str().map(str::to_string))
            })
            .unwrap_or_default();
        match phase.as_str() {
            "Succeeded" => counts.succeeded += 1,
            "Failed" => counts.failed += 1,
            _ => counts.nonterminal += 1,
        }
    }
    Ok(counts)
}

/// Distinct UIDs of mover Jobs carrying the schedule label (backup runs for
/// this scenario's Snapshots). Finished Jobs may be TTL-reaped, so callers
/// accumulate UIDs across polls — a NEW uid during the open window means the
/// gate leaked a launch.
async fn schedule_job_uids(jobs: &Api<Job>) -> Result<BTreeSet<String>, kube::Error> {
    let lp = ListParams::default().labels(&format!("{SCHEDULE_LABEL}={SCHEDULE}"));
    let list = jobs.list(&lp).await?;
    Ok(list.items.iter().filter_map(|j| j.uid()).collect())
}

/// Sum the values of every `metric{...}` sample whose label set contains all of
/// `labels`. Test-local Prometheus-text parsing, same pattern as
/// `steady_state.rs::reconciliations_by_kind`.
fn metric_sum(text: &str, metric: &str, labels: &[(&str, &str)]) -> Option<f64> {
    let mut sum = None;
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(&format!("{metric}{{")) else {
            continue;
        };
        let Some((label_str, value)) = rest.rsplit_once("} ") else {
            continue;
        };
        if !labels
            .iter()
            .all(|(k, v)| label_str.contains(&format!("{k}=\"{v}\"")))
        {
            continue;
        }
        if let Ok(v) = value.trim().parse::<f64>() {
            *sum.get_or_insert(0.0) += v;
        }
    }
    sum
}

/// The full breaker arc: baseline → outage (selector break) → breaker OPEN
/// (phase `Degraded`, consumers parked, no failure pile-up) → heal → automatic
/// recovery (`Ready`) → the parked slot's single catch-up backup → metrics.
/// The Alert-mode repository rides the same outage and must stay `Ready`
/// throughout (the opt-out contract).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn breaker_pauses_backups_during_outage_and_recovers() {
    let Some(world) = World::connect().await else {
        return;
    };
    // Filesystem for the shared `e2e-src` source PVC; Minio for the buckets.
    world
        .ensure(&[Need::Filesystem, Need::Minio])
        .await
        .expect("provision filesystem + MinIO fixtures");
    let client = world.client().clone();

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // --- 0. Re-entrancy: nextest's e2e profile RETRIES a failed test in the
    // same cluster, and a mid-arc panic can leave the selector broken and the
    // CRs behind — a retry must start from a clean slate, not fail fast on
    // AlreadyExists against half-dead state. Heal the selector first (Snapshot
    // finalizers need a reachable backend to drain), then drain any prior
    // attempt's CRs. All best-effort + wait-gone; a fresh cluster no-ops.
    set_minio_selector(&client, "minio")
        .await
        .expect("reset the minio Service selector");
    let _ = schedules.delete(SCHEDULE, &Default::default()).await;
    let _ = policies.delete(POLICY, &Default::default()).await;
    if let Ok(list) = backups.list(&Default::default()).await {
        for b in list.items {
            if let Some(n) = b.metadata.name.as_deref()
                && n.starts_with(SCHEDULE)
            {
                let _ = backups.delete(n, &Default::default()).await;
            }
        }
    }
    RestoreOutage::drain(&client).await;
    let _ = repos.delete(REPO, &Default::default()).await;
    let _ = repos.delete(ALERT_REPO, &Default::default()).await;
    wait_until(
        "prior-attempt CRs fully drained",
        default_timeout(),
        poll_interval(),
        || async {
            let gone = repos.get_opt(REPO).await?.is_none()
                && repos.get_opt(ALERT_REPO).await?.is_none()
                && policies.get_opt(POLICY).await?.is_none()
                && schedules.get_opt(SCHEDULE).await?.is_none();
            Ok(gone.then_some(()))
        },
    )
    .await
    .expect("prior-attempt CRs should drain before the fresh run");

    // --- 1. Baseline: repos Ready, one scheduled backup Succeeded. ------------
    repos
        .create(
            &PostParams::default(),
            &cr(breaker_repository_json(
                REPO,
                consts::BUCKET_BREAKER_REPO,
                None, // absent onFailure — the DEFAULT must be the breaker
            )),
        )
        .await
        .expect("create breaker Repository");
    repos
        .create(
            &PostParams::default(),
            &cr(breaker_repository_json(
                ALERT_REPO,
                consts::BUCKET_BREAKER_ALERT,
                Some("Alert"),
            )),
        )
        .await
        .expect("create Alert-mode Repository");
    policies
        .create(
            &PostParams::default(),
            &cr(common::snapshot_policy_json(
                E2E_NAMESPACE,
                POLICY,
                "Repository",
                REPO,
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create SnapshotPolicy");
    common::wait_phase(&repos, REPO, "Ready")
        .await
        .expect("breaker Repository should reach Ready");
    common::wait_phase(&repos, ALERT_REPO, "Ready")
        .await
        .expect("Alert-mode Repository should reach Ready");

    // Every-minute cron + runOnCreate for a fast baseline; concurrencyPolicy
    // defaults to Forbid — the bound the parked-Pending assertion rides on.
    schedules
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "SnapshotSchedule",
                "metadata": { "name": SCHEDULE, "namespace": E2E_NAMESPACE },
                "spec": {
                    "policyRef": { "name": POLICY },
                    "schedule": { "cron": "* * * * *", "runOnCreate": true }
                }
            })),
        )
        .await
        .expect("create SnapshotSchedule");

    wait_until(
        "a scheduled Snapshot Succeeds (baseline)",
        default_timeout(),
        poll_interval(),
        || async { Ok((phase_counts(&backups).await?.succeeded >= 1).then_some(())) },
    )
    .await
    .expect("baseline scheduled backup should Succeed");
    let baseline = phase_counts(&backups).await.expect("baseline counts");
    let mut seen_job_uids = schedule_job_uids(&jobs).await.expect("baseline Job uids");

    // #813: a populator Restore that has ALREADY filled a PVC, before the outage.
    let restore_outage = RestoreOutage::seed(&client, &backups).await;
    eprintln!(
        "[repo_breaker] baseline: {baseline:?}, {} Job uid(s)",
        seen_job_uids.len()
    );

    // --- 2..4: the outage window. Runs as a fallible block (anyhow::ensure!,
    // no panics) so the selector is ALWAYS restored afterwards — a failed
    // assertion must not leave MinIO broken for a same-run rerun.
    set_minio_selector(&client, "minio-offline")
        .await
        .expect("break the minio Service selector");

    let outage = async {
        // #813 round 1: the backend is gone but the repository still reads
        // Ready, so these launch a mover that can only fail at connect.
        restore_outage.launch_into_undetected_outage().await?;

        // 2. The breaker must OPEN: BackendReachable=False, then phase Degraded
        //    with Ready=False. Condition-gated first, phase second (two-pass
        //    heal discipline). While the breaker trips, the Failed population
        //    may grow by AT MOST `failureThreshold` (2 here): the debounce is
        //    real — every sensor tick below the threshold keeps the repository
        //    Ready, and one Forbid-bounded backup can legitimately fail inside
        //    each ~30-60s tick window. That bounded cost IS the design ("a
        //    few, not 53"); what must NEVER happen is one failure per schedule
        //    tick for the whole outage (the 53-Failed-CRs incident).
        let allowed_failed_during_trip = baseline.failed + 2;
        wait_until(
            &format!("{REPO} BackendReachable=False"),
            default_timeout(),
            poll_interval(),
            || async {
                let s = status_value(&repos.get(REPO).await?);
                Ok(
                    (condition(&s, "BackendReachable", "status").as_deref() == Some("False"))
                        .then_some(()),
                )
            },
        )
        .await?;
        // Resolves as soon as EITHER the breaker opens (Ok) or the Failed
        // population blows the bound (Err) — the pile-up must not have to wait
        // for a timeout to be diagnosed, but it also must not panic past the
        // selector restore below.
        let trip: Result<(), String> = wait_until(
            &format!("{REPO} phase=Degraded with Ready=False (breaker OPEN)"),
            default_timeout(),
            poll_interval(),
            || async {
                let counts = phase_counts(&backups).await?;
                if counts.failed > allowed_failed_during_trip {
                    return Ok(Some(Err(format!(
                        "Failed Snapshots piled up while the breaker was tripping: \
                         {} > allowed {} (baseline {} + the failureThreshold debounce window) — \
                         the #345 failure-per-tick regression",
                        counts.failed, allowed_failed_during_trip, baseline.failed
                    ))));
                }
                let s = status_value(&repos.get(REPO).await?);
                let open = s.get("phase").and_then(|p| p.as_str()) == Some("Degraded")
                    && condition(&s, "Ready", "status").as_deref() == Some("False");
                Ok(open.then_some(Ok(())))
            },
        )
        .await?;
        trip.map_err(|msg| anyhow::anyhow!(msg))?;
        let at_open = phase_counts(&backups).await?;
        anyhow::ensure!(
            at_open.failed <= allowed_failed_during_trip,
            "Failed count at breaker OPEN: {} > allowed {}",
            at_open.failed,
            allowed_failed_during_trip
        );
        seen_job_uids.extend(schedule_job_uids(&jobs).await?);
        eprintln!(
            "[repo_breaker] breaker OPEN: {at_open:?}, {} Job uid(s)",
            seen_job_uids.len()
        );

        // The Alert-mode repository sees the SAME outage but must stay Ready:
        // BackendReachable=False while the phase never leaves Ready (the
        // opt-out contract the old health_probe wipe test asserted globally).
        let alert: Result<(), String> = wait_until(
            &format!("{ALERT_REPO} BackendReachable=False while staying Ready"),
            default_timeout(),
            poll_interval(),
            || async {
                let s = status_value(&repos.get(ALERT_REPO).await?);
                let phase = s
                    .get("phase")
                    .and_then(|p| p.as_str())
                    .unwrap_or("")
                    .to_string();
                if phase != "Ready" {
                    return Ok(Some(Err(format!(
                        "onFailure: Alert must keep the repository Ready through an \
                         outage, got phase {phase:?} — the opt-out contract is broken"
                    ))));
                }
                Ok(
                    (condition(&s, "BackendReachable", "status").as_deref() == Some("False"))
                        .then_some(Ok(())),
                )
            },
        )
        .await?;
        alert.map_err(|msg| anyhow::anyhow!(msg))?;

        // #813 round 2: a NEW claim on the already-used populator, now that the
        // repository is known not Ready. It must be held, not launched.
        restore_outage.claim_while_degraded().await?;

        // 3. Hold the breaker open across ~2.5 schedule slots. Every poll:
        //    the phase stays Degraded (STABLE while open — no Initializing
        //    flap), parked Pending Snapshots stay ≤ 1 (the Forbid bound: one
        //    pinned catch-up, never one per slot), the Failed population does
        //    not grow, and no NEW backup mover Job is launched.
        let deadline = Instant::now() + OPEN_HOLD;
        while Instant::now() < deadline {
            let counts = phase_counts(&backups).await?;
            anyhow::ensure!(
                counts.nonterminal <= 1,
                "concurrencyPolicy Forbid must bound parked Pending Snapshots at 1 \
                 while the breaker is open, saw {} nonterminal ({counts:?})",
                counts.nonterminal
            );
            anyhow::ensure!(
                counts.failed == at_open.failed,
                "no Snapshot may FAIL while the breaker is open (the gate parks \
                 them Pending): failed went {} → {}",
                at_open.failed,
                counts.failed
            );
            let s = status_value(&repos.get(REPO).await?);
            let phase = s.get("phase").and_then(|p| p.as_str()).unwrap_or("");
            anyhow::ensure!(
                phase == "Degraded",
                "the phase must hold Degraded STABLY while the breaker is open \
                 (the M4 launch-phase guarantee), saw {phase:?}"
            );
            let now_uids = schedule_job_uids(&jobs).await?;
            let new: Vec<_> = now_uids.difference(&seen_job_uids).cloned().collect();
            anyhow::ensure!(
                new.is_empty(),
                "a NEW backup mover Job was launched while the breaker was open \
                 (the gate leaked): {new:?}"
            );
            tokio::time::sleep(poll_interval()).await;
        }
        let at_heal = phase_counts(&backups).await?;
        eprintln!("[repo_breaker] held open {OPEN_HOLD:?}: {at_heal:?}");
        // #813: after the whole hold, nothing of the restores has failed for
        // good and the held claim still has no mover.
        restore_outage.assert_waiting_at_end_of_outage().await?;
        Ok::<PhaseCounts, anyhow::Error>(at_heal)
    }
    .await;

    // 4. ALWAYS heal the selector, even when the outage block failed; only then
    //    propagate the block's result.
    let healed = set_minio_selector(&client, "minio").await;
    let at_heal = outage.expect("outage-window assertions");
    healed.expect("restore the minio Service selector");

    // Recovery: the strict retry loop re-connects (120s→600s backoff) and any
    // successful connect heals the repository — no operator action, no spec
    // change. See RECOVERY_TIMEOUT for the budget rationale.
    wait_until(
        &format!("{REPO} recovers to Ready"),
        RECOVERY_TIMEOUT,
        poll_interval(),
        || async {
            let s = status_value(&repos.get(REPO).await?);
            Ok((s.get("phase").and_then(|p| p.as_str()) == Some("Ready")).then_some(()))
        },
    )
    .await
    .expect("repository must heal to Ready automatically after the backend returns");
    // The whole outage produced at most ONE pinned catch-up CR (Forbid), so at
    // recovery the herd is provably absent: ≤ 1 nonterminal Snapshot exists.
    let at_ready = phase_counts(&backups).await.expect("counts at recovery");
    assert!(
        at_ready.nonterminal <= 1,
        "at recovery there must be at most the single pinned catch-up Snapshot, \
         saw {} nonterminal ({at_ready:?})",
        at_ready.nonterminal
    );
    assert_eq!(
        at_ready.failed, at_heal.failed,
        "no Snapshot may fail during the recovery wait (the gate stays closed \
         until Ready)"
    );

    // The parked slot fires exactly once: a NEW Succeeded Snapshot appears, and
    // the Failed population never grows. (After recovery the every-minute cron
    // resumes on its own, so "exactly one catch-up" is asserted as the FIRST
    // new success arriving with zero new failures — a later natural slot's
    // success is indistinguishable from a catch-up by design, and the herd
    // bound above already proved the outage minted only one pending CR.)
    wait_until(
        "the parked slot's catch-up backup Succeeds",
        default_timeout(),
        poll_interval(),
        || async {
            let counts = phase_counts(&backups).await?;
            assert_eq!(
                counts.failed, at_heal.failed,
                "recovery must not fail Snapshots ({counts:?})"
            );
            Ok((counts.succeeded > at_heal.succeeded).then_some(()))
        },
    )
    .await
    .expect("the pinned stale slot must fire its catch-up backup after recovery");

    // #813: every restore caught in the outage finishes on its own.
    restore_outage.assert_recovered().await;

    // The Alert-mode repository is still Ready (it never left).
    let alert_status = status_value(&repos.get(ALERT_REPO).await.expect("get alert repo"));
    assert_eq!(
        alert_status.get("phase").and_then(|p| p.as_str()),
        Some("Ready"),
        "the Alert-mode repository must be Ready after the outage"
    );

    // 5. Metrics: the trip was counted, and no Snapshot is gated any more.
    //    Scraped inside a wait loop so a collection-cycle race can settle
    //    instead of flaking.
    wait_until(
        "breaker metrics reflect the trip and the drained gate",
        default_timeout(),
        poll_interval(),
        || async {
            let text = scrape_controller_metrics(&client)
                .await
                .map_err(|e| kube::Error::Service(e.into()))?;
            let trips = metric_sum(
                &text,
                "kopiur_repository_breaker_trips_total",
                &[("kind", "Repository"), ("name", REPO)],
            )
            .unwrap_or(0.0);
            let gated = metric_sum(&text, "kopiur_snapshot_gated", &[("policy", POLICY)]);
            let ok = trips >= 1.0 && matches!(gated, None | Some(0.0));
            if !ok {
                eprintln!("[repo_breaker] metrics not settled yet: trips={trips}, gated={gated:?}");
            }
            Ok(ok.then_some(()))
        },
    )
    .await
    .expect(
        "kopiur_repository_breaker_trips_total must count the trip and \
         kopiur_snapshot_gated must be absent-or-0 after recovery",
    );

    // Cleanup (best-effort; the shard tears the cluster down anyway).
    RestoreOutage::drain(&client).await;
    let _ = schedules.delete(SCHEDULE, &DeleteParams::default()).await;
    let _ = policies.delete(POLICY, &DeleteParams::default()).await;
    let _ = repos.delete(REPO, &DeleteParams::default()).await;
    let _ = repos.delete(ALERT_REPO, &DeleteParams::default()).await;
}

// --- #813: restores caught in a repository outage ----------------------------

/// The populator `Restore` that fills a PVC before the outage.
const POPULATOR: &str = "e2e-breaker-populator";
/// Its claims: filled before the outage, launched into it, created while Degraded.
const CLAIM_BEFORE: &str = "e2e-breaker-claim-before";
const CLAIM_UNDETECTED: &str = "e2e-breaker-claim-undetected";
const CLAIM_DEGRADED: &str = "e2e-breaker-claim-degraded";
/// Direct restores launched into the undetected outage: the default (retry
/// without a cap), the cap, and the off switch.
const DIRECT_RETRY: &str = "e2e-breaker-direct-retry";
const DIRECT_CAPPED: &str = "e2e-breaker-direct-capped";
const DIRECT_FAIL: &str = "e2e-breaker-direct-fail";

/// How long a restore may take to finish once the repository is `Ready` again:
/// its own backoff (at most the 10m ceiling) plus the Job.
const RESTORE_RECOVERY_TIMEOUT: Duration = Duration::from_secs(900);

/// The restores that ride the outage window. See the module doc.
struct RestoreOutage {
    restores: Api<Restore>,
    pvcs: Api<PersistentVolumeClaim>,
    jobs: Api<Job>,
    /// The baseline Snapshot every restore reads.
    seed: String,
    /// Whether a populator-aware CSI class is installed. Without one only the
    /// direct restores run.
    populator: bool,
}

impl RestoreOutage {
    /// Delete everything this struct creates, tolerating absence. Restores
    /// first, so nothing re-creates a populate Job for a claim being deleted.
    async fn drain(client: &Client) {
        let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        for r in [POPULATOR, DIRECT_RETRY, DIRECT_CAPPED, DIRECT_FAIL] {
            let _ = restores.delete(r, &DeleteParams::default()).await;
        }
        for c in [CLAIM_BEFORE, CLAIM_UNDETECTED, CLAIM_DEGRADED] {
            let _ = pvcs.delete(c, &DeleteParams::default()).await;
        }
        let _ = wait_until(
            "prior-attempt restores drained",
            default_timeout(),
            poll_interval(),
            || async {
                for r in [POPULATOR, DIRECT_RETRY, DIRECT_CAPPED, DIRECT_FAIL] {
                    if restores.get_opt(r).await?.is_some() {
                        return Ok(None);
                    }
                }
                for c in [CLAIM_BEFORE, CLAIM_UNDETECTED, CLAIM_DEGRADED] {
                    if pvcs.get_opt(c).await?.is_some() {
                        return Ok(None);
                    }
                }
                Ok(Some(()))
            },
        )
        .await;
    }

    /// Pick the baseline Snapshot, and (with CSI) have the populator fill one
    /// PVC so it is a `Restore` that has already been used.
    async fn seed(client: &Client, backups: &Api<Snapshot>) -> Self {
        let lp = ListParams::default().labels(&format!("{SCHEDULE_LABEL}={SCHEDULE}"));
        let seed = backups
            .list(&lp)
            .await
            .expect("list scheduled Snapshots")
            .items
            .into_iter()
            .find(|b| {
                serde_json::to_value(&b.status)
                    .ok()
                    .and_then(|s| s.get("phase").and_then(|p| p.as_str()).map(str::to_string))
                    .as_deref()
                    == Some("Succeeded")
            })
            .map(|b| b.name_any())
            .expect("the baseline produced a Succeeded Snapshot to restore");
        let this = Self {
            restores: Api::namespaced(client.clone(), E2E_NAMESPACE),
            pvcs: Api::namespaced(client.clone(), E2E_NAMESPACE),
            jobs: Api::namespaced(client.clone(), E2E_NAMESPACE),
            seed,
            populator: common::csi_class_present_or_skip(client, common::CSI_STORAGE_CLASS).await,
        };
        if this.populator {
            // One mover attempt per Job, so a connect failure is observed in
            // seconds rather than after three pod back-offs.
            let mut populator = common::populator_restore_json(POPULATOR, REPO, &this.seed);
            populator["spec"]["failurePolicy"] = serde_json::json!({ "backoffLimit": 0 });
            this.restores
                .create(&PostParams::default(), &cr(populator))
                .await
                .expect("create the populator Restore");
            this.create_claim(CLAIM_BEFORE)
                .await
                .expect("create the first claim");
            this.wait_claim(CLAIM_BEFORE, default_timeout(), |c| {
                c.get("phase").and_then(|p| p.as_str()) == Some("Populated")
            })
            .await
            .expect("the populator fills its first PVC before the outage");
        }
        this
    }

    async fn create_claim(&self, name: &str) -> anyhow::Result<()> {
        self.pvcs
            .create(
                &PostParams::default(),
                &cr(common::claiming_pvc_json(
                    name,
                    common::CSI_STORAGE_CLASS,
                    POPULATOR,
                )),
            )
            .await?;
        Ok(())
    }

    /// A direct `Restore` of the seed into the shared destination PVC, with
    /// `policy` merged in.
    fn direct_json(&self, name: &str, policy: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Restore",
            "metadata": { "name": name, "namespace": E2E_NAMESPACE },
            "spec": {
                "repository": { "kind": "Repository", "name": REPO },
                "source": { "snapshotRef": { "name": self.seed } },
                "target": { "pvcRef": { "name": consts::PVC_DST } },
                "failurePolicy": { "backoffLimit": 0 },
                "policy": policy,
            }
        })
    }

    async fn restore_status(&self, name: &str) -> Result<serde_json::Value, kube::Error> {
        let r = self.restores.get(name).await?;
        Ok(serde_json::to_value(&r.status).unwrap_or(serde_json::Value::Null))
    }

    /// Poll claim `pvc`'s record under the populator until `done` accepts it.
    async fn wait_claim(
        &self,
        pvc: &str,
        timeout: Duration,
        done: impl Fn(&serde_json::Value) -> bool,
    ) -> anyhow::Result<()> {
        wait_until(
            &format!("{POPULATOR} claim {pvc}"),
            timeout,
            poll_interval(),
            || async {
                let status = self.restore_status(POPULATOR).await?;
                let claim = status.get("claims").and_then(|c| c.get(pvc)).cloned();
                Ok(claim.filter(|c| done(c)).map(|_| ()))
            },
        )
        .await
    }

    /// Poll a direct restore's status until `done` accepts it; a status `bad`
    /// accepts fails at once with the status, instead of waiting out a timeout.
    async fn wait_direct(
        &self,
        name: &str,
        timeout: Duration,
        done: impl Fn(&serde_json::Value) -> bool,
        bad: impl Fn(&serde_json::Value) -> bool,
    ) -> anyhow::Result<()> {
        let outcome: Result<(), String> = wait_until(
            &format!("direct restore {name}"),
            timeout,
            poll_interval(),
            || async {
                let status = self.restore_status(name).await?;
                if bad(&status) {
                    return Ok(Some(Err(format!(
                        "{name} reached a state it must not: {status}"
                    ))));
                }
                Ok(done(&status).then_some(Ok(())))
            },
        )
        .await?;
        outcome.map_err(|m| anyhow::anyhow!(m))
    }

    /// Round 1. The backend is down and nobody knows yet.
    async fn launch_into_undetected_outage(&self) -> anyhow::Result<()> {
        self.restores
            .create(
                &PostParams::default(),
                &cr(self.direct_json(DIRECT_RETRY, serde_json::json!({}))),
            )
            .await?;
        self.restores
            .create(
                &PostParams::default(),
                &cr(self.direct_json(
                    DIRECT_CAPPED,
                    serde_json::json!({ "repositoryRetry": { "maxAttempts": 1 } }),
                )),
            )
            .await?;
        self.restores
            .create(
                &PostParams::default(),
                &cr(self.direct_json(
                    DIRECT_FAIL,
                    serde_json::json!({ "onRepositoryUnavailable": "Fail" }),
                )),
            )
            .await?;
        if self.populator {
            self.create_claim(CLAIM_UNDETECTED).await?;
        }

        let attempts = |v: &serde_json::Value| {
            v.get("retry")
                .and_then(|r| r.get("attempts"))
                .and_then(|a| a.as_u64())
                .unwrap_or(0)
        };
        let phase = |v: &serde_json::Value| {
            v.get("phase")
                .and_then(|p| p.as_str())
                .unwrap_or("")
                .to_string()
        };
        let ready_reason = |v: &serde_json::Value| condition(v, "Ready", "reason");

        // The default: back to Pending with the failure counted and the reason
        // kept. `attempts` is asserted, not the Ready reason: once the breaker
        // opens, the repository gate re-words a Pending restore as
        // `RepositoryNotReady`.
        self.wait_direct(
            DIRECT_RETRY,
            default_timeout(),
            |s| attempts(s) >= 1 && phase(s) == "Pending",
            |s| ready_reason(s).as_deref() == Some("RepositoryRetriesExhausted"),
        )
        .await?;
        let status = self.restore_status(DIRECT_RETRY).await?;
        anyhow::ensure!(
            status
                .get("retry")
                .and_then(|r| r.get("lastFailure"))
                .and_then(|f| f.get("class"))
                .and_then(|c| c.as_str())
                == Some("RepositoryUnavailable"),
            "the retry record must say why the attempt failed: {status}"
        );
        // The failed Job is removed so the next attempt can use the name.
        wait_until(
            &format!("{DIRECT_RETRY} failed mover Job removed"),
            default_timeout(),
            poll_interval(),
            || async {
                Ok(self
                    .jobs
                    .get_opt(DIRECT_RETRY)
                    .await?
                    .is_none()
                    .then_some(()))
            },
        )
        .await?;

        // The cap: one failed attempt, then final under its own reason.
        self.wait_direct(
            DIRECT_CAPPED,
            default_timeout(),
            |s| {
                phase(s) == "Failed"
                    && ready_reason(s).as_deref() == Some("RepositoryRetriesExhausted")
            },
            |_| false,
        )
        .await?;
        // The off switch: final at once, exactly as before #813, no retry record.
        self.wait_direct(
            DIRECT_FAIL,
            default_timeout(),
            |s| phase(s) == "Failed",
            |s| attempts(s) >= 1,
        )
        .await?;
        let status = self.restore_status(DIRECT_FAIL).await?;
        anyhow::ensure!(
            attempts(&status) == 0
                && ready_reason(&status).as_deref() != Some("RepositoryRetriesExhausted"),
            "onRepositoryUnavailable: Fail must not count or retry anything: {status}"
        );

        if self.populator {
            self.wait_claim(CLAIM_UNDETECTED, default_timeout(), |c| {
                attempts(c) >= 1 && phase(c) == "Pending" && c.get("job").is_none()
            })
            .await?;
            // The prime PVC is kept for the next attempt: a connect failure
            // wrote nothing into it.
            let status = self.restore_status(POPULATOR).await?;
            let claim = &status["claims"][CLAIM_UNDETECTED];
            anyhow::ensure!(
                claim.get("pvcPrime").and_then(|p| p.as_str()).is_some(),
                "a claim waiting to retry keeps its prime PVC: {claim}"
            );
            // The claim that was filled before the outage is untouched.
            anyhow::ensure!(
                status["claims"][CLAIM_BEFORE]["phase"] == "Populated",
                "an already-filled claim must not be disturbed: {status}"
            );
        }
        eprintln!(
            "[repo_breaker] restores launched into the undetected outage are waiting to retry"
        );
        Ok(())
    }

    /// Round 2: the issue's exact case.
    async fn claim_while_degraded(&self) -> anyhow::Result<()> {
        if !self.populator {
            return Ok(());
        }
        self.create_claim(CLAIM_DEGRADED).await?;
        self.wait_claim(CLAIM_DEGRADED, default_timeout(), |c| {
            c.get("phase").and_then(|p| p.as_str()) == Some("Pending")
                && c.get("reason").and_then(|r| r.as_str()) == Some("RepositoryNotReady")
        })
        .await?;
        eprintln!("[repo_breaker] a new claim on the already-used populator is held");
        Ok(())
    }

    /// After the whole hold: still waiting, nothing failed for good, and the
    /// held claim never got a mover.
    async fn assert_waiting_at_end_of_outage(&self) -> anyhow::Result<()> {
        let direct = self.restore_status(DIRECT_RETRY).await?;
        anyhow::ensure!(
            direct.get("phase").and_then(|p| p.as_str()) == Some("Pending"),
            "a direct restore caught in the outage must still be Pending at its end, \
             never Failed: {direct}"
        );
        if !self.populator {
            return Ok(());
        }
        let status = self.restore_status(POPULATOR).await?;
        for claim in [CLAIM_UNDETECTED, CLAIM_DEGRADED] {
            let record = &status["claims"][claim];
            anyhow::ensure!(
                record["phase"] == "Pending",
                "claim {claim} must still be Pending at the end of the outage: {record}"
            );
        }
        let held = &status["claims"][CLAIM_DEGRADED];
        anyhow::ensure!(
            held.get("job").is_none() && held.get("retry").is_none(),
            "a claim created while the repository was Degraded must never have launched \
             a mover (no Job, nothing to retry): {held}"
        );
        anyhow::ensure!(
            status.get("phase").and_then(|p| p.as_str()) != Some("Failed"),
            "a populator with claims waiting on the repository must not report Failed: {status}"
        );
        Ok(())
    }

    /// After the heal: everything finishes without anyone touching it.
    async fn assert_recovered(&self) {
        self.wait_direct(
            DIRECT_RETRY,
            RESTORE_RECOVERY_TIMEOUT,
            |s| s.get("phase").and_then(|p| p.as_str()) == Some("Completed"),
            |s| s.get("phase").and_then(|p| p.as_str()) == Some("Failed"),
        )
        .await
        .expect("a direct restore caught in the outage completes once the repository returns");
        let status = self
            .restore_status(DIRECT_RETRY)
            .await
            .expect("read the recovered restore");
        assert!(
            status.get("retry").is_none(),
            "a restore that completed has no retry left to track: {status}"
        );
        if !self.populator {
            return;
        }
        for claim in [CLAIM_UNDETECTED, CLAIM_DEGRADED] {
            self.wait_claim(claim, RESTORE_RECOVERY_TIMEOUT, |c| {
                c.get("phase").and_then(|p| p.as_str()) == Some("Populated")
                    && c.get("retry").is_none()
            })
            .await
            .unwrap_or_else(|e| {
                panic!("claim {claim} must be populated on its own after the outage: {e}")
            });
            wait_until(
                &format!("PVC {claim} Bound"),
                default_timeout(),
                poll_interval(),
                || async {
                    let pvc = self.pvcs.get(claim).await?;
                    let bound = pvc.status.and_then(|s| s.phase).as_deref() == Some("Bound");
                    Ok(bound.then_some(()))
                },
            )
            .await
            .unwrap_or_else(|e| panic!("PVC {claim} must bind after the outage: {e}"));
        }
        eprintln!("[repo_breaker] every restore caught in the outage finished on its own");
    }
}
