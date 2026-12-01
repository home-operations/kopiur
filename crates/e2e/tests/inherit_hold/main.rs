//! e2e: the live-pod security-context INHERIT hold and its heal (#464) — a
//! `workloadSelector` inherit that resolves nothing parks the run on its own
//! registered gate, and the gate clears once the workload is back.
//!
//! Split out of `mover_config.rs` (same `moverdefaults` repo subpath, which that
//! file owns) into its OWN binary and CI shard: the scale-to-zero and staged
//! copyMethod scenarios wait out real scheduling and run ~11 minutes together,
//! which left `reshape-core` a few minutes from the 30-minute job limit — one slow
//! artifact download away from a cancelled shard.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; driven by
//! `mise run //crates/e2e:test`. Skips gracefully without a cluster.

#![cfg(all(unix, feature = "e2e"))]

use common::*;
use kopiur_e2e::common;

use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client};

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::events::v1::Event;
use kopiur_api::{Repository, Snapshot, SnapshotPolicy};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, default_timeout, poll_interval, wait_until};

mod scale_to_zero;
mod staged_copy_method;

// --- #464: the dedicated hold for an unresolvable live-pod inherit ------------
//
// Both scenarios reuse the `moverdefaults` repo subpath `mover_config.rs` owns, deliberately:
// a new subpath must be added to `consts::REPO_SUBPATHS` AND the `node-seed` mise task in
// lockstep, and nothing here needs repo isolation. What DOES matter is that every mover
// touching that repo runs as the SAME uid — kopia writes its control files 0600, so a repo
// bootstrapped by 65532 is unreadable to a 1000 sibling (the reason
// `security_context_compat`'s scenario (g) needed its own). So the workload pins uid 65532 and
// proves inheritance through `runAsGroup` instead, which kopia does not care about.

/// The workload whose securityContext is inherited: a scalable `Deployment` (NOT a bare Pod —
/// scaling it to zero and back is the scenario), labelled for the policy's `workloadSelector`.
///
/// `runAsUser: 65532` keeps the mover able to read the shared repo (see the module note);
/// `runAsGroup` is the tell-tale, because the hardened default is 65532 for both, so a UID
/// assertion alone could not distinguish "inherited" from "defaulted".
fn inherit_workload_deployment(name: &str, replicas: i32, run_as_group: i64) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "replicas": replicas,
            "selector": { "matchLabels": { "app": name } },
            "template": {
                "metadata": { "labels": { "app": name } },
                "spec": {
                    "containers": [{
                        "name": "app",
                        "image": "registry.k8s.io/pause:3.9",
                        "securityContext": {
                            "runAsUser": 65532,
                            "runAsGroup": run_as_group,
                            "runAsNonRoot": true
                        }
                    }]
                }
            }
        }
    })
}

/// Scale a `Deployment` to `replicas` and wait until that many pods are `readyReplicas`.
async fn scale_workload(client: &Client, name: &str, replicas: i32) {
    let deploys: Api<Deployment> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    deploys
        .patch_scale(
            name,
            &PatchParams::apply("kopiur-e2e").force(),
            &Patch::Apply(serde_json::json!({
                "apiVersion": "autoscaling/v1",
                "kind": "Scale",
                "metadata": { "name": name, "namespace": E2E_NAMESPACE },
                "spec": { "replicas": replicas }
            })),
        )
        .await
        .unwrap_or_else(|e| panic!("scale {name} to {replicas}: {e}"));
    wait_until(
        &format!("{name} at {replicas} ready replica(s)"),
        default_timeout(),
        poll_interval(),
        || async {
            let d = deploys.get(name).await?;
            let ready = d
                .status
                .as_ref()
                .and_then(|s| s.ready_replicas)
                .unwrap_or(0);
            Ok((ready == replicas).then_some(()))
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{name} never settled at {replicas} ready replica(s): {e}"));
}

/// This Snapshot's `SecurityContextResolved` condition (status, reason, message), or `None`
/// when it is absent — the absence IS the assertion for the fallback scenario.
async fn security_context_resolved(
    backups: &Api<Snapshot>,
    name: &str,
) -> Option<(String, String, String)> {
    let b = backups.get_opt(name).await.ok().flatten()?;
    b.status.as_ref().and_then(|s| {
        s.conditions
            .iter()
            .find(|c| c.type_ == kopiur_api::consts::SECURITY_CONTEXT_RESOLVED_CONDITION)
            .map(|c| (c.status.clone(), c.reason.clone(), c.message.clone()))
    })
}

/// Wait until `SecurityContextResolved` reaches `(want_status, want_reason)`, returning its
/// message.
async fn wait_security_context_resolved(
    backups: &Api<Snapshot>,
    name: &str,
    want_status: &str,
    want_reason: &str,
) -> String {
    wait_until(
        &format!("SecurityContextResolved={want_status} ({want_reason}) on {name}"),
        default_timeout(),
        poll_interval(),
        || async {
            Ok(security_context_resolved(backups, name)
                .await
                .filter(|(status, reason, _)| status == want_status && reason == want_reason)
                .map(|(_, _, message)| message))
        },
    )
    .await
    .unwrap_or_else(|e| {
        panic!("{name} never reported SecurityContextResolved={want_status} ({want_reason}): {e}")
    })
}
