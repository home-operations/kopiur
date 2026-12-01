//! e2e regression guards for the **TTL-reap re-run loop**: mover Jobs self-reap
//! via `ttlSecondsAfterFinished`, and a reconciler that keys "the work is done"
//! on the Job's *existence* (ephemeral) instead of the CR's *status* (durable)
//! re-creates the Job — and re-executes the work — after every reap, forever.
//!
//! Found live: every Snapshot in a real cluster re-ran its full backup every
//! ~61 minutes (TTL 3600 + reconcile latency); a foreign-owned repository's
//! Maintenance respawned a yield Job on the same year-old cron slot each hour;
//! and a Job-TTL shorter than `catalog.refreshInterval` would silently pin a
//! repository's re-scan cadence to the TTL.
//!
//! Each scenario drives the real pipeline with a tiny `ttlSecondsAfterFinished`
//! (5s) so the kube TTL controller reaps the finished Job in-test, then asserts
//! the Job **stays gone** and the status stays byte-identical. On the buggy
//! code every one of these fails: the Job reappears within seconds of the reap
//! (Snapshot owns its Job, so the deletion event itself re-triggered it) or of
//! the explicit reconcile pokes (Repository/Maintenance ride requeues).
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

use std::time::Duration;

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use kube::api::{DeleteParams, Patch, PatchParams, PostParams};
use kube::{Api, Client, ResourceExt};
use serde::de::DeserializeOwned;

use kopiur_api::{Maintenance, Repository, Snapshot, SnapshotPolicy};
use kopiur_e2e::builders::{self, SeedStep};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, consts, default_timeout, poll_interval, wait, wait_until,
};

mod maintenance_jobs;
mod repository_jobs;
mod snapshot_jobs;

/// Deserialize a CR from a JSON literal into its typed kube object.
fn cr<T: DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).expect("CR JSON deserializes into typed object")
}

/// The repository password Secret the chart-installed operator reads.
const CREDS_SECRET: &str = "kopia-creds";

/// How long the mover Jobs in these scenarios linger after finishing. Small so
/// the kube TTL controller reaps them in-test; large enough that the controller
/// reliably observes the terminal state first.
const JOB_TTL_SECONDS: i64 = 5;

/// How long a reaped Job must STAY gone. On the buggy code the re-create
/// happened within seconds of the deletion event / reconcile poke, so this
/// window is generous.
const QUIET_WINDOW: Duration = Duration::from_secs(45);

/// Poll a CR until `status.phase == want_phase`.
async fn wait_phase<K>(api: &Api<K>, name: &str, want_phase: &str) -> anyhow::Result<()>
where
    K: kube::Resource + Clone + DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    wait_until(
        &format!("{name} phase={want_phase}"),
        default_timeout(),
        poll_interval(),
        || async {
            match api.get_opt(name).await? {
                Some(obj) => {
                    let v = serde_json::to_value(&obj).unwrap_or_default();
                    let phase = v
                        .get("status")
                        .and_then(|s| s.get("phase"))
                        .and_then(|p| p.as_str())
                        .unwrap_or("");
                    Ok((phase == want_phase).then_some(()))
                }
                None => Ok(None),
            }
        },
    )
    .await
}

/// Read a CR's `status` as JSON (or `null` if absent).
async fn status_json<K>(api: &Api<K>, name: &str) -> serde_json::Value
where
    K: kube::Resource + Clone + DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    match api.get_opt(name).await.ok().flatten() {
        Some(obj) => serde_json::to_value(&obj)
            .ok()
            .and_then(|v| v.get("status").cloned())
            .unwrap_or(serde_json::Value::Null),
        None => serde_json::Value::Null,
    }
}

/// Wait until the Job named `name` is GONE (the kube TTL controller reaped it).
async fn wait_job_reaped(jobs: &Api<Job>, name: &str) {
    wait_until(
        &format!("Job {name} TTL-reaped"),
        default_timeout(),
        poll_interval(),
        || async { Ok(jobs.get_opt(name).await?.is_none().then_some(())) },
    )
    .await
    .expect("finished Job should be reaped by its ttlSecondsAfterFinished");
}

/// Assert the Job named exactly `name` does not exist at any point during
/// [`QUIET_WINDOW`]. THE regression assertion: on the buggy code the reaped Job
/// reappears here (a re-run always reuses the deterministic Job name).
async fn assert_job_stays_gone(jobs: &Api<Job>, name: &str, while_doing: &str) {
    let deadline = tokio::time::Instant::now() + QUIET_WINDOW;
    while tokio::time::Instant::now() < deadline {
        if let Some(j) = jobs.get_opt(name).await.expect("get Job") {
            panic!(
                "TTL-rerun regression while {while_doing}: Job {} was re-created at {:?} \
                 after its predecessor was TTL-reaped",
                j.name_any(),
                j.metadata.creation_timestamp
            );
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// Force a reconcile of a CR by bumping a metadata annotation (no `generation`
/// change). Repository/Maintenance do not `.owns()` their Jobs, so the TTL reap
/// does not wake them — on the buggy code it is the NEXT reconcile that
/// re-creates the Job, and this poke makes that deterministic and immediate.
async fn poke<K>(api: &Api<K>, name: &str, nonce: &str)
where
    K: kube::Resource + Clone + DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    let patch = serde_json::json!({
        "metadata": { "annotations": { "kopiur-e2e/reconcile-poke": nonce } }
    });
    api.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .expect("poke CR with an annotation to force a reconcile");
}

/// Delete any leftover CR of the same name and wait it out, then create fresh —
/// a reused cluster must not 409 (and a leftover already-terminal CR would make
/// the scenario vacuous). Mirrors `run_seeder`'s leftover handling.
async fn recreate<K>(api: &Api<K>, obj: &K)
where
    K: kube::Resource + Clone + DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    let name = obj.meta().name.clone().expect("CR has a name");
    if api
        .get_opt(&name)
        .await
        .expect("query leftover CR")
        .is_some()
    {
        let _ = api.delete(&name, &DeleteParams::default()).await;
        wait_until(
            &format!("leftover {name} is gone"),
            default_timeout(),
            poll_interval(),
            || async { Ok(api.get_opt(&name).await?.is_none().then_some(())) },
        )
        .await
        .expect("leftover CR should delete (finalizers included)");
    }
    api.create(&PostParams::default(), obj)
        .await
        .expect("create CR");
}

/// Run a foreign seeder pod to completion (deleting any leftover of the same
/// name first, so a reused cluster can't 409 or replay a finished pod).
async fn run_seeder(client: &Client, name: &str, steps: &[SeedStep<'_>]) {
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    if pods
        .get_opt(name)
        .await
        .expect("query seeder pod")
        .is_some()
    {
        let _ = pods.delete(name, &DeleteParams::default()).await;
        wait_until(
            &format!("leftover seeder pod {name} is gone"),
            default_timeout(),
            poll_interval(),
            || async { Ok(pods.get_opt(name).await?.is_none().then_some(())) },
        )
        .await
        .expect("leftover seeder pod should delete");
    }
    pods.create(
        &PostParams::default(),
        &builders::foreign_kopia_pod(E2E_NAMESPACE, name, steps),
    )
    .await
    .expect("create foreign kopia seeder pod");
    wait::pod_succeeded(client, E2E_NAMESPACE, name)
        .await
        .expect("foreign kopia seeder pod should succeed");
}
