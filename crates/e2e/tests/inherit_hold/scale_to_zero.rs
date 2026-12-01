//! The inherit hold while the workload is scaled to zero, and the pinned-fallback escape.

use super::*;

/// #464 — THE HEADLINE for the hold. A `workloadSelector` inherit whose workload is scaled to
/// ZERO, with no explicit `mover.securityContext` to fall back on, must PARK the run
/// (`phase: Pending`, `SecurityContextResolved=False`/`InheritSourceMissing`, a Warning Event
/// naming the selector, and NO mover Job) instead of failing with an opaque generic
/// `MissingDependency`.
///
/// Then — the half that only an e2e can prove — scaling the workload back UP must let the SAME
/// Snapshot proceed with no re-apply, **and must CLEAR the gate**. That clear is the
/// regression guard for the inverse bug: `kubectl kopiur doctor` suppresses a stale structural
/// gate only for a TERMINAL phase, so a `Running`/`Succeeded` Snapshot still carrying the
/// `False` would be reported as "blocked … it will wait forever", for the whole mover run.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn inherit_holds_when_the_workload_is_scaled_to_zero_then_heals_on_scale_up() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_repo(&client, "moverdefaults").await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let deploys: Api<Deployment> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let events: Api<Event> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo = "e2e-hold-repo";
    let policy = "e2e-hold-policy";
    let backup = "e2e-hold-backup";
    let workload = "e2e-hold-wl";

    // Create the workload FIRST and let it settle, so the scale-to-zero below is a real
    // transition from a known-good state rather than a never-existed one.
    create_idempotent(
        &deploys,
        &cr(inherit_workload_deployment(workload, 1, 4321)),
        "create the inherit-source Deployment",
    )
    .await;
    scale_workload(&client, workload, 1).await;

    create_idempotent(
        &repos,
        &cr(repository_json(
            repo,
            "moverdefaults",
            serde_json::json!({}),
        )),
        "create Repository",
    )
    .await;
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("Repository should bootstrap to Ready");

    // The recipe: inherit from the labelled workload, and pin NOTHING else. The absent
    // `mover.securityContext` is the scenario — with one that pins a runAsUser this run would
    // take the fallback path instead (the second scenario below).
    create_idempotent(
        &policies,
        &cr(snapshot_policy_json(
            E2E_NAMESPACE,
            policy,
            "Repository",
            repo,
            serde_json::json!({
                "mover": {
                    "inheritSecurityContextFrom": {
                        "workloadSelector": { "podSelector": { "matchLabels": { "app": workload } } }
                    }
                }
            }),
        )),
        "create SnapshotPolicy with a workloadSelector inherit and no fallback",
    )
    .await;

    // Quiesce the workload — the case the whole feature is for.
    scale_workload(&client, workload, 0).await;

    create_idempotent(
        &backups,
        &cr(snapshot_json(
            E2E_NAMESPACE,
            backup,
            policy,
            serde_json::json!({}),
        )),
        "create Snapshot",
    )
    .await;

    // (1) HELD, with the registered gate and a message that NAMES the selector — the
    //     reporter's actual ask in #464 ("a warning naming the selector … is the thing I'd
    //     have wanted most").
    let message =
        wait_security_context_resolved(&backups, backup, "False", "InheritSourceMissing").await;
    assert!(
        message.contains(&format!("app={workload}")),
        "the hold message must name the selector that matched nothing: {message}"
    );
    assert!(
        message.contains("held"),
        "the message must say the run is held, not merely that something failed: {message}"
    );
    wait_phase(&backups, backup, "Pending")
        .await
        .expect("the held Snapshot must park at phase Pending, not Failed");

    // (2) NO mover Job. Launching one would run the backup at the mover image's own uid —
    //     the wrong-UID backup the hold exists to prevent.
    assert!(
        jobs.get_opt(backup)
            .await
            .expect("list mover Jobs")
            .is_none(),
        "a held run must not launch a mover Job"
    );

    // (3) A Warning Event carrying the gate's reason and the remediation action, so the hold
    //     is visible to `kubectl describe` and not only in the condition.
    let ev = wait_until(
        "an InheritSourceMissing Warning Event regarding the Snapshot",
        default_timeout(),
        poll_interval(),
        || async {
            let list = events.list(&ListParams::default()).await?;
            Ok(list.items.into_iter().find(|e| {
                e.type_.as_deref() == Some("Warning")
                    && e.reason.as_deref() == Some("InheritSourceMissing")
                    && e.regarding.as_ref().is_some_and(|r| {
                        r.kind.as_deref() == Some("Snapshot") && r.name.as_deref() == Some(backup)
                    })
            }))
        },
    )
    .await
    .expect("the hold must publish a Warning Event, not park silently");
    assert_eq!(
        ev.action.as_deref(),
        Some("ScaleWorkloadOrPinMoverRunAsUser"),
        "the Event action is the remediation hint `kubectl describe` surfaces"
    );
    assert!(
        ev.note
            .unwrap_or_default()
            .contains(&format!("app={workload}")),
        "the Event note must name the selector too"
    );

    // (4) SCALE BACK UP: the same Snapshot proceeds with no re-apply…
    scale_workload(&client, workload, 1).await;
    let job = wait_for_job(&jobs, backup).await;
    assert_eq!(
        job_container_sc(&job).and_then(|sc| sc.run_as_group),
        Some(4321),
        "the mover must carry the workload's INHERITED runAsGroup — proving the run resumed \
         through the inherit path, not by defaulting"
    );
    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("the previously-held Snapshot must complete once the workload is back");

    // (5) …and the gate is CLEARED. THE Important-1 guard: without the heal this condition
    //     stays `False` through `Running` and `Succeeded`, and `doctor` — which suppresses a
    //     stale gate only on a terminal phase — reports a healthy, finished backup as
    //     "blocked … it will wait forever".
    let (status, reason, _) = security_context_resolved(&backups, backup)
        .await
        .expect("the condition must still be present, healed rather than removed");
    assert_eq!(
        (status.as_str(), reason.as_str()),
        ("True", "InheritSourceResolved"),
        "the hold must heal once resolution succeeds, or doctor keeps reporting a phantom block"
    );

    // Cleanup.
    let _ = backups.delete(backup, &DeleteParams::default()).await;
    let _ = policies.delete(policy, &DeleteParams::default()).await;
    let _ = repos.delete(repo, &DeleteParams::default()).await;
    let _ = deploys.delete(workload, &DeleteParams::default()).await;
}

/// #464 — the negative half, and the guard that the fix did not break the working case. The
/// SAME scaled-to-zero workload, but the recipe ALSO pins `mover.securityContext.runAsUser`:
/// that context is the deliberate fallback, so the run must PROCEED and must carry NO
/// `SecurityContextResolved` condition at all — only the advisory
/// `SecurityContextInherited=False`/`InheritFallback`.
///
/// This is the arm a careless fix breaks: parking here would turn every working
/// inherit-with-fallback recipe into a wedged backup the moment its workload restarted.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn inherit_with_a_pinned_fallback_uid_proceeds_and_never_writes_the_hold() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    ensure_repo(&client, "moverdefaults").await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let deploys: Api<Deployment> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    let repo = "e2e-fbhold-repo";
    let policy = "e2e-fbhold-policy";
    let backup = "e2e-fbhold-backup";
    let workload = "e2e-fbhold-wl";

    // A Deployment that exists but is scaled to zero: the selector is right, there is simply
    // no live pod to read — byte-identical circumstances to the scenario above.
    create_idempotent(
        &deploys,
        &cr(inherit_workload_deployment(workload, 0, 4321)),
        "create the (quiesced) inherit-source Deployment",
    )
    .await;

    create_idempotent(
        &repos,
        &cr(repository_json(
            repo,
            "moverdefaults",
            serde_json::json!({}),
        )),
        "create Repository",
    )
    .await;
    wait_phase(&repos, repo, "Ready")
        .await
        .expect("Repository should bootstrap to Ready");

    // The difference from the scenario above, and the only one: an explicit context that PINS
    // an identity. `runAsGroup: 1234` is the tell-tale — `runAsUser` stays 65532 so the mover
    // can read the shared repo, but 65532 is also the hardened default, so the group is what
    // proves the explicit context (not a default) reached the Job.
    create_idempotent(
        &policies,
        &cr(snapshot_policy_json(
            E2E_NAMESPACE,
            policy,
            "Repository",
            repo,
            serde_json::json!({
                "mover": {
                    "inheritSecurityContextFrom": {
                        "workloadSelector": { "podSelector": { "matchLabels": { "app": workload } } }
                    },
                    "securityContext": { "runAsUser": 65532, "runAsGroup": 1234, "runAsNonRoot": true }
                }
            }),
        )),
        "create SnapshotPolicy with a workloadSelector inherit AND a pinned fallback",
    )
    .await;
    create_idempotent(
        &backups,
        &cr(snapshot_json(
            E2E_NAMESPACE,
            backup,
            policy,
            serde_json::json!({}),
        )),
        "create Snapshot",
    )
    .await;

    // A Job at all is the point: the fallback keeps backups running while the app is down.
    let job = wait_for_job(&jobs, backup).await;
    assert_eq!(
        job_container_sc(&job).and_then(|sc| sc.run_as_group),
        Some(1234),
        "the mover must run on the EXPLICIT fallback context, not a default"
    );
    wait_phase(&backups, backup, "Succeeded")
        .await
        .expect("a fallback run must complete, not be held");

    // The hold condition must never have been written — this run was never blocked, so
    // `doctor` must see nothing here at all.
    assert!(
        security_context_resolved(&backups, backup).await.is_none(),
        "a run that took the fallback must carry NO SecurityContextResolved condition; writing \
         one (even True) would make every fallback run look like it had been parked"
    );

    // …and the advisory report still fires, so the fallback is not silent.
    let inherited = backups
        .get(backup)
        .await
        .expect("get Snapshot")
        .status
        .and_then(|s| {
            s.conditions
                .iter()
                .find(|c| c.type_ == "SecurityContextInherited")
                .map(|c| (c.status.clone(), c.reason.clone()))
        });
    assert_eq!(
        inherited,
        Some(("False".to_string(), "InheritFallback".to_string())),
        "the fallback must still be REPORTED as advisory — the run is not tracking the workload"
    );

    // Cleanup.
    let _ = backups.delete(backup, &DeleteParams::default()).await;
    let _ = policies.delete(policy, &DeleteParams::default()).await;
    let _ = repos.delete(repo, &DeleteParams::default()).await;
    let _ = deploys.delete(workload, &DeleteParams::default()).await;
}
