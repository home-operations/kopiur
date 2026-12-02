//! The breaker pauses backups through a repository outage and recovers after it.

use super::*;
const ALERT_REPO: &str = "e2e-breaker-alert";
const POLICY: &str = "e2e-breaker-pol";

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
                let s = status_of(&repos.get(REPO).await?);
                Ok(
                    (condition_field(&s, "BackendReachable", "status").as_deref() == Some("False"))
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
                let s = status_of(&repos.get(REPO).await?);
                let open = s.get("phase").and_then(|p| p.as_str()) == Some("Degraded")
                    && condition_field(&s, "Ready", "status").as_deref() == Some("False");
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
                let s = status_of(&repos.get(ALERT_REPO).await?);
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
                    (condition_field(&s, "BackendReachable", "status").as_deref() == Some("False"))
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
            let s = status_of(&repos.get(REPO).await?);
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
            let s = status_of(&repos.get(REPO).await?);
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
    let alert_status = status_of(&repos.get(ALERT_REPO).await.expect("get alert repo"));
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
