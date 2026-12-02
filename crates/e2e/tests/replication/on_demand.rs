//! An on-demand replication run from the run-requested annotation.

use super::*;

/// Issue #380: an ON-DEMAND run, requested with the `run-requested`
/// annotation, on a replication whose cron cannot fire again for months.
///
/// The schedule is `0 5 1 1 *` (05:00 on 1 January). A brand-new replication is
/// always immediately due — the scheduler anchors an unrun CR a year back — so
/// the CR takes exactly ONE catch-up run, which stamps `status.lastReplicated`
/// and re-anchors the next slot to next January. From that point the annotation
/// is the only thing in the cluster that can produce another run, which is what
/// makes the second `lastReplicated` a proof rather than a coincidence.
///
/// It pins the halves a unit test cannot reach: the requested run rides the
/// ordinary mover path (a real `sync-to`, tagged `run-trigger: manual` on its
/// Job), and `status.manualRun` answers the exact timestamp requested.
///
/// It then pins issue #394 against a REAL apiserver: a follow-up request parked
/// as `Pending` must carry no `completedAt` VALUE from the finished run, which
/// only the explicit-null serialization achieves (the apiserver may delete the
/// key or store the null; either way the stale stamp is gone).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn repository_replication_runs_on_demand_from_the_run_requested_annotation() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_seed(
        &client,
        "e2e-repl-run-src",
        "e2e-repl-run-policy",
        "e2e-repl-run-seed",
        "repl-run-src",
    )
    .await;
    ensure_repo(&client, "repl-run-dst").await;

    let repls: Api<RepositoryReplication> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let name = "e2e-repl-run";
    repls
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "RepositoryReplication",
                "metadata": { "name": name, "namespace": E2E_NAMESPACE },
                "spec": {
                    "sourceRef": { "kind": "Repository", "name": "e2e-repl-run-src" },
                    "destination": { "filesystem": { "path": "/repo-dst", "volume": { "pvc": { "name": consts::isolated_repo_pvc("repl-run-dst") } } } },
                    // Yearly: one catch-up run now, then nothing until January.
                    "schedule": { "cron": "0 5 1 1 *" }
                }
            })),
        )
        .await
        .expect("create RepositoryReplication with a yearly schedule");

    // The one catch-up run, whose timestamp becomes the baseline the requested
    // run must move.
    let first = wait_until(
        "the initial catch-up run stamps status.lastReplicated",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repls, name).await;
            Ok(s.get("lastReplicated")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string))
        },
    )
    .await
    .expect("the catch-up run should stamp status.lastReplicated");

    let requested_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    repls
        .patch(
            name,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "metadata": { "annotations": {
                    kopiur_api::consts::RUN_REQUESTED_ANNOTATION: requested_at
                } }
            })),
        )
        .await
        .expect("annotate the replication with a run request");

    // A SECOND run happens even though no cron slot is due — only the
    // annotation can have caused it.
    wait_until(
        "the requested run stamps a NEW status.lastReplicated",
        default_timeout(),
        poll_interval(),
        || {
            let first = first.clone();
            let repls = repls.clone();
            async move {
                let s = status_json(&repls, name).await;
                Ok(s.get("lastReplicated")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty() && *v != first)
                    .map(str::to_string))
            }
        },
    )
    .await
    .expect("the requested run should execute and re-stamp status.lastReplicated");

    // …and the controller answers the EXACT request in status.manualRun.
    let manual = wait_until(
        "status.manualRun reaches a terminal phase",
        default_timeout(),
        poll_interval(),
        || async {
            let s = status_json(&repls, name).await;
            Ok(s.get("manualRun")
                .filter(|m| {
                    matches!(
                        m.get("phase").and_then(|p| p.as_str()),
                        Some("Succeeded" | "Failed")
                    )
                })
                .cloned())
        },
    )
    .await
    .expect("the controller should record a terminal status.manualRun");
    assert_eq!(
        manual.get("phase").and_then(|v| v.as_str()),
        Some("Succeeded"),
        "manualRun: {manual}"
    );
    assert_eq!(
        manual.get("requestedAt").and_then(|v| v.as_str()),
        Some(requested_at.as_str()),
        "manualRun must pin the timestamp that was requested; got {manual}"
    );
    assert!(
        manual
            .get("completedAt")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty()),
        "a terminal manual run must record completedAt; got {manual}"
    );

    // The controller→metrics contract: the requested run's Job is tagged as
    // manual, which is what `kopiur_replication_runs_total{trigger}` reads.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let selector = format!(
        "app.kubernetes.io/component=replication,kopiur.home-operations.com/replication={name}"
    );
    let triggers: Vec<String> = jobs
        .list(&ListParams::default().labels(&selector))
        .await
        .expect("list replication Jobs")
        .items
        .iter()
        .filter_map(|j| {
            j.metadata
                .annotations
                .as_ref()?
                .get("kopiur.home-operations.com/run-trigger")
                .cloned()
        })
        .collect();
    assert!(
        triggers.iter().any(|t| t == "manual"),
        "the requested run's Job must be tagged run-trigger: manual; got {triggers:?}"
    );

    // Issue #394: a FOLLOW-UP request must not inherit the finished run's
    // `completedAt`. The non-terminal patch serializes an explicit null; the
    // apiserver then either DELETES the key (plain RFC-7386) or stores the null
    // verbatim — a nullable CRD field on k8s 1.33 was observed keeping it. Both
    // converge on the property that matters and the assertion below tests
    // exactly that: no stale timestamp survives under the fresh `Pending`.
    //
    // Suspending is what makes the park deterministic (#380 records an
    // unanswered request as `Pending` and stops). Ordering hazard: the
    // reconciler checks `spec.suspend` BEFORE the run request, but annotating an
    // un-suspended CR can spawn the Job and record `Running` before the suspend
    // lands — so both fields ride ONE patch.
    let second_request = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    repls
        .patch(
            name,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "metadata": { "annotations": {
                    kopiur_api::consts::RUN_REQUESTED_ANNOTATION: second_request
                } },
                "spec": { "suspend": true }
            })),
        )
        .await
        .expect("suspend and re-request in one patch");

    let parked = wait_until(
        "the follow-up request parks as Pending on the suspended replication",
        default_timeout(),
        poll_interval(),
        || {
            let repls = repls.clone();
            let want = second_request.clone();
            async move {
                let s = status_json(&repls, name).await;
                Ok(s.get("manualRun")
                    .filter(|m| {
                        m.get("phase").and_then(|p| p.as_str()) == Some("Pending")
                            && m.get("requestedAt").and_then(|r| r.as_str()) == Some(want.as_str())
                    })
                    .cloned())
            }
        },
    )
    .await
    .expect("the suspended replication should record the new request as Pending");
    assert!(
        parked
            .get("completedAt")
            .is_none_or(serde_json::Value::is_null),
        "a non-terminal manualRun must carry NO completedAt VALUE — absent or an \
         explicit null are both fine (the apiserver picks), but the previous run's \
         stamp must not still be standing; got {parked}"
    );

    // #689 finding 2: the suspended arm stamps `phase: Suspended`, and nothing
    // replaced it on resume until the next run ENDED — so the console showed a
    // running replication as "Suspended". Unsuspend and require the phase to
    // leave `Suspended` (the parked request starts a run, so it reads
    // `Replicating`, or already `Succeeded`).
    wait_until(
        "the suspended replication reports phase Suspended",
        default_timeout(),
        poll_interval(),
        || {
            let repls = repls.clone();
            async move {
                let s = status_json(&repls, name).await;
                Ok((s.get("phase").and_then(|p| p.as_str()) == Some("Suspended")).then_some(()))
            }
        },
    )
    .await
    .expect("a suspended replication reports phase Suspended");
    repls
        .patch(
            name,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({ "spec": { "suspend": false } })),
        )
        .await
        .expect("unsuspend");
    let resumed = wait_until(
        "the resumed replication's phase leaves Suspended",
        default_timeout(),
        poll_interval(),
        || {
            let repls = repls.clone();
            async move {
                let s = status_json(&repls, name).await;
                let phase = s.get("phase").and_then(|p| p.as_str()).map(str::to_string);
                Ok(phase.filter(|p| p != "Suspended"))
            }
        },
    )
    .await
    .expect("a resumed replication must not keep reporting phase Suspended");
    assert!(
        ["Replicating", "Pending", "Succeeded"].contains(&resumed.as_str()),
        "unexpected phase after resume: {resumed}"
    );

    let _ = repls.delete(name, &DeleteParams::default()).await;
}
