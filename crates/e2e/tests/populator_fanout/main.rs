//! #443 — a populator `Restore` fills EVERY claiming PVC, each from its own
//! per-PVC kopia source path.
//!
//! Two bugs in one report, and this file guards both:
//!
//! * **Fan-out.** `claiming_pvc` LISTed the namespace and `.find()`-ed the FIRST
//!   claimant, so with a `pvcSelector` policy and N claiming PVCs, claimants
//!   2..N sat `Pending` forever while the `Restore` reported `Completed`.
//! * **Cross-volume.** A `fromPolicy` restore of a selector policy resolved
//!   `source_path: None`, which becomes the kopia filter `user@host:` — an EMPTY
//!   path that matches EVERY member — so the one PVC that did get filled could
//!   be filled with a DIFFERENT volume's data. That one is silent: a green
//!   restore holding the wrong bytes.
//!
//! CSI-conditional (`csi_class_present_or_skip`) on purpose. The harness's
//! static hostPath PVCs all share one source directory, so they physically
//! cannot prove cross-volume isolation — a test over them would pass with the
//! bug still present. The policy uses `groupBy: None` + `copyMethod: Direct`
//! (as `multi_pvc_group.rs` does) so no VolumeGroupSnapshot/VolumeSnapshot CRDs
//! are involved: this needs a populator-aware provisioner, not the snapshot
//! machinery.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;

use common::*;
use k8s_openapi::api::core::v1::PersistentVolumeClaim;
use kopiur_api::{Restore, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};
use kube::ResourceExt;
use kube::api::{Api, DeleteParams, PostParams};

mod failure_isolation;
mod fanout;

/// A THIRD distinct `backup=` label value, alongside `multi_pvc_group.rs`'s
/// `fanout` and `group`.
///
/// The scenarios share one cluster and one namespace and none of them deletes
/// its PVCs, so a shared value would make this selector match volumes belonging
/// to another test — failing on a count assertion that has nothing to do with
/// what this file tests, and only in whichever order nextest happened to pick.
const RESTORE_LABEL_VALUE: &str = "restorefanout";

/// The repo subpath this file owns. Keep in lockstep with `REPO_SUBPATHS`
/// (`kopiur_e2e::consts`) and the `e2e-node-seed` mise task.
const REPO_SUBPATH: &str = "populator-fanout";

const REPO: &str = "e2e-repo-popfanout";
const POLICY: &str = "e2e-popfanout-policy";
const SCHEDULE: &str = "e2e-popfanout-schedule";

/// The two source volumes, with the markers that prove which is which.
const SOURCES: [(&str, &str); 2] = [
    ("e2e-popfan-alpha", "alpha-bytes"),
    ("e2e-popfan-bravo", "bravo-bytes"),
];

/// A `pvcSelector` `SnapshotPolicy` over [`RESTORE_LABEL_VALUE`], with an
/// optional overlay merged into its spec.
fn selector_policy_json(name: &str, strategy: &str, extra: serde_json::Value) -> serde_json::Value {
    // Build the spec CONTENTS, then lay `extra` over them key-by-key. NOT
    // `merge_spec`: that helper merges into a full CR's `spec` and would
    // silently drop an overlay handed a bare spec object — which is exactly
    // how the fail-closed test once created a single-source policy under the
    // shared identity and was refused by the identity-collision guard.
    let mut spec = serde_json::json!({
        "sources": [ {
            "pvcSelector": {
                "labelSelector": {
                    "matchLabels": { BACKUP_LABEL_KEY: RESTORE_LABEL_VALUE }
                }
            },
            "sourcePathStrategy": strategy
        } ],
        // No VolumeGroupSnapshot / VolumeSnapshot machinery: this file is
        // about the populator handshake, not about staging.
        "groupBy": "None",
        "copyMethod": "Direct",
        "identity": { "username": "popfanout", "hostname": "e2e" }
    });
    if let (serde_json::Value::Object(base), serde_json::Value::Object(more)) = (&mut spec, extra) {
        base.extend(more);
    }
    snapshot_policy_json(E2E_NAMESPACE, name, "Repository", REPO, spec)
}

/// Back the two labelled source PVCs up under one selector policy, then DELETE
/// them — the disaster this file recovers from. Leaves the repository holding
/// one kopia source path per volume.
///
/// **Fully idempotent, because every test in this file calls it.** Three things
/// make that true, and each was a real failure in review:
///
/// * `clear_scenario_leftovers` drops the schedule, the policy and the previous
///   call's `Snapshot` CRs. Without it the children accumulate (children are
///   `Retain`ed on schedule deletion) and the "exactly two children" wait can
///   never be satisfied a second time.
/// * `drop_csi_pvc` removes each source PVC **and its seed Pod**, and waits.
///   Without it the `Succeeded` seed Pod survives, the next `create` fails
///   `AlreadyExists`, the fresh PVC binds EMPTY, and every marker assertion in
///   the file fails for a reason unrelated to what it tests. It also clears a
///   PVC left behind unlabelled by test 2's `target.pvc`, which would otherwise
///   make the selector match one volume instead of two.
/// * `csi_pvc_with_data` now waits for its seed Pod to SUCCEED, not merely for
///   the PVC to bind, so the backup below can never capture an empty volume.
async fn seed_two_member_backups(client: &kube::Client) {
    ensure_repo(client, REPO_SUBPATH).await;
    clear_scenario_leftovers(client, SCHEDULE, POLICY).await;
    for (name, _) in SOURCES {
        drop_csi_pvc(client, name).await;
    }
    let repos: Api<kopiur_api::Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let schedules: Api<SnapshotSchedule> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    create_idempotent(
        &repos,
        &cr(repository_json(REPO, REPO_SUBPATH, serde_json::json!({}))),
        "create Repository",
    )
    .await;
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("the fan-out repository must reach Ready");

    for (name, marker) in SOURCES {
        csi_pvc_with_data(client, name, RESTORE_LABEL_VALUE, marker).await;
    }

    create_idempotent(
        &policies,
        &cr(selector_policy_json(
            POLICY,
            "PvcName",
            serde_json::json!({}),
        )),
        "create selector SnapshotPolicy",
    )
    .await;
    // `runOnCreate` fires immediately.
    create_idempotent(
        &schedules,
        &cr(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotSchedule",
            "metadata": { "name": SCHEDULE, "namespace": E2E_NAMESPACE },
            "spec": {
                "policyRef": { "name": POLICY },
                "schedule": { "cron": "0 3 * * *", "runOnCreate": true }
            }
        })),
        "create SnapshotSchedule",
    )
    .await;

    wait_until(
        "two fanned-out source Snapshots",
        default_timeout(),
        poll_interval(),
        || async { Ok((children_of(client, POLICY).await.len() == 2).then_some(())) },
    )
    .await
    .expect("a 2-PVC selector policy must produce exactly 2 Snapshots");

    let mut paths = Vec::new();
    for child in children_of(client, POLICY).await {
        let name = child.name_any();
        wait_phase(&backups, &name, "Succeeded")
            .await
            .unwrap_or_else(|e| panic!("source Snapshot {name} should succeed: {e}"));
        let s = status_json(&backups, &name).await;
        paths.push(
            s["resolved"]["sources"][0]["sourcePath"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        );
    }
    paths.sort();
    paths.dedup();
    assert_eq!(
        paths.len(),
        2,
        "each member must be backed up under its OWN kopia source path, or the restore \
         side has nothing to tell them apart: {paths:?}"
    );

    // Stop the schedule so nothing re-snapshots the restored volumes mid-test,
    // and delete the sources (with their seed pods): the restore has to bring
    // them back.
    let _ = schedules.delete(SCHEDULE, &DeleteParams::default()).await;
    for (name, _) in SOURCES {
        drop_csi_pvc(client, name).await;
    }
}

/// A `fromPolicy` populator `Restore` over [`POLICY`], optionally pinning
/// `source.fromPolicy.sourcePath` and/or an explicit `target`.
fn fanout_restore_json(
    name: &str,
    policy: &str,
    source_path: Option<&str>,
    target: serde_json::Value,
) -> serde_json::Value {
    let mut from_policy = serde_json::json!({ "name": policy });
    if let Some(path) = source_path {
        from_policy["sourcePath"] = serde_json::Value::String(path.to_string());
    }
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": REPO },
            "source": { "fromPolicy": from_policy },
            "target": target
        }
    })
}

/// Purge one scenario's leftovers so a crashed previous try cannot poison it.
///
/// Must run BEFORE [`seed_two_member_backups`] in any scenario whose claims
/// reuse a source PVC's name: a try that failed with its `Restore` still
/// standing leaves a claiming PVC behind under that name, and the seed would
/// adopt it. Each claim goes with EVERY Pod mounting it (see
/// [`drop_csi_pvc`]), not just the `<claim>-reader` this file names, so a reader
/// a panicked try left `Pending` cannot hold it `Terminating`.
async fn clear_restore(client: &kube::Client, restore: &str, claims: &[&str]) {
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = restores.delete(restore, &DeleteParams::default()).await;
    for claim in claims {
        drop_csi_pvc(client, claim).await;
    }
    wait_until(
        &format!("leftovers of {restore} are gone"),
        default_timeout(),
        poll_interval(),
        || async { Ok(restores.get_opt(restore).await?.is_none().then_some(())) },
    )
    .await
    .unwrap_or_else(|e| panic!("a previous try's {restore} must clear first: {e}"));
}

/// `status.claims` as a plain map, for per-claim assertions.
async fn claims_of(
    client: &kube::Client,
    restore: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    status_json(&restores, restore)
        .await
        .get("claims")
        .and_then(|c| c.as_object())
        .cloned()
        .unwrap_or_default()
}

/// Run a one-shot pod asserting `claim`'s `marker.txt` holds `expect`.
///
/// `restore` names the `Restore` that fills `claim` (when one does), so a reader
/// that never runs fails with the populator's own account of the claim — its
/// `status.claims` record, every PVC, the populate Jobs and their pods' logs,
/// and the namespace's Warning Events — instead of the bare "did not finish;
/// logs: <empty>" a never-scheduled pod produces. That bare line is all the
/// CI failures of this file ever recorded: the shard timed out before its
/// cluster-level diagnostics dump could run.
async fn assert_marker(
    client: &kube::Client,
    reader: &str,
    claim: &str,
    expect: &str,
    restore: Option<&str>,
) {
    use k8s_openapi::api::core::v1::Pod;
    use kopiur_e2e::{builders, wait};
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = pods.delete(reader, &DeleteParams::default()).await;
    let script = format!("test \"$(cat /mnt/marker.txt)\" = '{expect}'");
    pods.create(
        &PostParams::default(),
        &builders::one_shot_pod(
            E2E_NAMESPACE,
            reader,
            &["sh", "-c", &script],
            &[(claim, "/mnt")],
        ),
    )
    .await
    .expect("create reader pod");
    if let Err(e) = wait::pod_succeeded(client, E2E_NAMESPACE, reader).await {
        // Bounded: a slow apiserver must not hold the test past CI's job timeout,
        // which would lose this report AND the reader cleanup below.
        let diagnostics = wait::diagnostics_within(
            std::time::Duration::from_secs(90),
            claim_diagnostics(client, reader, claim, restore),
        )
        .await;
        // Delete the reader before panicking: a non-terminal pod mounting
        // `claim` pins it `Terminating` (pvc-protection), which is exactly the
        // leftover that used to poison every nextest retry of this file.
        let _ = pods.delete(reader, &DeleteParams::default()).await;
        panic!("{claim} must hold marker {expect:?}: {e}\n{diagnostics}");
    }
    let _ = pods.delete(reader, &DeleteParams::default()).await;
}

/// Everything that explains why `claim` never reached a running reader: the
/// reader's status, the `Restore`'s record of the claim, every PVC in the
/// namespace (the claim, its `prime-<uid>`, and anything a previous scenario
/// left in the way), the populate Jobs with their pods' status and logs, and
/// the namespace's Warning Events.
///
/// Best-effort — a read that fails is reported in place, never fatal — because
/// it only ever runs on the way to a panic.
async fn claim_diagnostics(
    client: &kube::Client,
    reader: &str,
    claim: &str,
    restore: Option<&str>,
) -> String {
    use k8s_openapi::api::core::v1::Pod;
    use std::fmt::Write as _;

    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let mut out = String::from("==== populator claim diagnostics ====\n");
    match pods.get_opt(reader).await {
        Ok(Some(p)) => {
            let _ = writeln!(out, "-- reader pod {reader}: {:#}", pod_summary(&p));
        }
        other => {
            let _ = writeln!(out, "-- reader pod {reader}: {other:?}");
        }
    }
    if let Some(restore) = restore {
        let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
        let status = status_json(&restores, restore).await;
        let _ = writeln!(
            out,
            "-- Restore {restore}: phase={} conditions={:#}\n   claims={:#}",
            status["phase"], status["conditions"], status["claims"]
        );
    }
    write_pvc_diagnostics(client, &mut out).await;
    let _ = writeln!(
        out,
        "-- Pods mounting {claim}: {:?}",
        pods.list(&kube::api::ListParams::default())
            .await
            .map(|l| kopiur_e2e::pvc::pods_mounting_claim(&l.items, claim))
    );
    if let Some(restore) = restore {
        write_job_diagnostics(client, restore, &mut out).await;
    }
    write_warning_events(client, &mut out).await;
    out
}

/// A pod's scheduling/run state, compact enough to read in a panic message.
fn pod_summary(p: &k8s_openapi::api::core::v1::Pod) -> serde_json::Value {
    serde_json::json!({
        "name": p.metadata.name,
        "phase": p.status.as_ref().and_then(|s| s.phase.clone()),
        "node": p.spec.as_ref().and_then(|s| s.node_name.clone()),
        "conditions": p.status.as_ref().map(|s| s.conditions.clone()),
        "containers": p.status.as_ref().map(|s| s.container_statuses.clone()),
    })
}

/// One line per PVC: phase, bound volume, deletion state, finalizers,
/// annotations (the `selected-node` / prime bookkeeping) and `dataSourceRef`.
async fn write_pvc_diagnostics(client: &kube::Client, out: &mut String) {
    use std::fmt::Write as _;
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    match pvcs.list(&kube::api::ListParams::default()).await {
        Ok(list) => {
            for p in list.items {
                let _ = writeln!(
                    out,
                    "-- PVC {}: phase={:?} volume={:?} deleting={} finalizers={:?} \
                     annotations={:?} dataSourceRef={:?}",
                    p.metadata.name.as_deref().unwrap_or_default(),
                    p.status.as_ref().and_then(|s| s.phase.clone()),
                    p.spec.as_ref().and_then(|s| s.volume_name.clone()),
                    p.metadata.deletion_timestamp.is_some(),
                    p.metadata.finalizers,
                    p.metadata.annotations,
                    p.spec.as_ref().and_then(|s| s.data_source_ref.clone()),
                );
            }
        }
        Err(e) => {
            let _ = writeln!(out, "-- PVC list failed: {e}");
        }
    }
}

/// The Jobs named after `restore` (its per-claim populate movers) with each
/// pod's status and log tail — where an in-Job resolution or restore failure
/// shows up.
async fn write_job_diagnostics(client: &kube::Client, restore: &str, out: &mut String) {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::Pod;
    use kube::api::ListParams;
    use std::fmt::Write as _;
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let list = match jobs.list(&ListParams::default()).await {
        Ok(list) => list.items,
        Err(e) => {
            let _ = writeln!(out, "-- Job list failed: {e}");
            return;
        }
    };
    for job in list.iter().filter(|j| {
        j.metadata
            .name
            .as_deref()
            .is_some_and(|n| n.starts_with(restore))
    }) {
        let name = job.metadata.name.clone().unwrap_or_default();
        let _ = writeln!(
            out,
            "-- Job {name}: conditions={:#}",
            serde_json::json!(job.status.as_ref().map(|s| s.conditions.clone()))
        );
        let selector = format!("job-name={name}");
        let Ok(job_pods) = pods.list(&ListParams::default().labels(&selector)).await else {
            continue;
        };
        for p in job_pods.items {
            let pod_name = p.metadata.name.clone().unwrap_or_default();
            let _ = writeln!(out, "   pod: {:#}", pod_summary(&p));
            let logs = kopiur_e2e::wait::pod_logs(client, E2E_NAMESPACE, &pod_name)
                .await
                .unwrap_or_else(|e| format!("<logs unavailable: {e}>"));
            let lines: Vec<&str> = logs.lines().collect();
            let tail = &lines[lines.len().saturating_sub(60)..];
            let _ = writeln!(out, "   logs (tail):\n{}", tail.join("\n"));
        }
    }
}

/// The namespace's last 40 Warning Events, oldest first.
async fn write_warning_events(client: &kube::Client, out: &mut String) {
    use k8s_openapi::api::core::v1::Event;
    use std::fmt::Write as _;
    let events: Api<Event> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    match events.list(&kube::api::ListParams::default()).await {
        Ok(list) => {
            let mut warnings: Vec<_> = list
                .items
                .into_iter()
                .filter(|e| e.type_.as_deref() == Some("Warning"))
                .collect();
            warnings.sort_by(|a, b| a.last_timestamp.cmp(&b.last_timestamp));
            let _ = writeln!(out, "-- Warning Events (last 40):");
            for e in &warnings[warnings.len().saturating_sub(40)..] {
                let _ = writeln!(
                    out,
                    "   {} {}/{} x{}: {}",
                    e.reason.as_deref().unwrap_or_default(),
                    e.involved_object.kind.as_deref().unwrap_or_default(),
                    e.involved_object.name.as_deref().unwrap_or_default(),
                    e.count.unwrap_or(1),
                    e.message.as_deref().unwrap_or_default(),
                );
            }
        }
        Err(e) => {
            let _ = writeln!(out, "-- Event list failed: {e}");
        }
    }
}
