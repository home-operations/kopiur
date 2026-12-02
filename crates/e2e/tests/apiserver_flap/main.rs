//! API-server disruption resilience e2e. Two scenarios, and the difference
//! between them is the point:
//!
//! 1. **Flap** (the 2026-07 EMFILE incident) — the control plane gets OOM-killed
//!    repeatedly. Connections DROP, so the client sees fast errors. The operator
//!    must survive it (no fd exhaustion, no runaway crash/lease churn) and
//!    converge once it returns. Some disruption is legal here.
//! 2. **Stall** (issue #319) — the apiserver is SIGSTOPped: connections stay
//!    open and nothing is answered. Leadership must be **retained**, with zero
//!    abdications, zero lease transitions and zero restarts.
//!
//! Scenario 2 exists because scenario 1 structurally cannot catch #319. A killed
//! apiserver produces fast errors, and the pre-fix renew loop retried those
//! correctly; it was *slow* failures it could not survive, because the
//! per-attempt timeout and the abdication budget were the same number. The flap
//! scenario ran green throughout the entire production incident.
//!
//! ## What this is (and is not)
//!
//! The flap scenario is a resilience guard, not a strict fail-without-fix
//! reproducer: a kind-scale fleet may not reach EMFILE at the default NOFILE
//! limit even on the pre-fix code. The strict regression tests are hermetic (the
//! reconcile concurrency cap, transport-error Event suppression, bounded
//! publishes, requeue jitter, client timeouts, the renew window). What it DOES
//! catch is a reintroduced crash-loop, any `Too many open files` in the
//! controller log, runaway lease transitions, and a controller that fails to
//! reconcile after recovery. The stall scenario, by contrast, IS a strict
//! reproducer — it fails on the pre-#319 renew loop.
//!
//! ## Shard isolation (load-bearing)
//!
//! Sequential scenarios; the binary OWNS its CI shard — it kills
//! (`kopiur_e2e::flap_apiserver`) and stops (`kopiur_e2e::stall_apiserver`) the
//! kube-apiserver process on the kind node, which no other test may race.
//! Host-side disruption from a scenario has precedent (mass_deletion flips its
//! repo dir read-only mid-test).
//!
//! The two scenarios must not interleave — a SIGSTOP during the flap's recovery
//! would make both unreadable — so the shard runs single-threaded. `stall`
//! reads its own baseline after the controller is settled, so it tolerates
//! running after `flap` in the same shard.

#![cfg(all(unix, feature = "e2e"))]

use std::time::Duration;

use kube::Api;
use kube::api::{LogParams, PostParams};

use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::api::core::v1::Pod;

use kopiur_api::{Repository, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, consts, default_timeout, flap_apiserver, poll_interval, wait_until,
};

use common::{cr, wait_phase};
use kopiur_e2e::common;

mod convergence;
mod leadership_stall;

/// The election Lease name (the chart sets `KOPIUR_LEASE_NAME` to the release
/// fullname; the harness installs release `kopiur`).
const LEASE_NAME: &str = "kopiur";
/// Controller pod name prefix (`<fullname>-controller-<hash>-<rand>`).
const CONTROLLER_POD_PREFIX: &str = "kopiur-controller-";

/// The controller pod (name, total container restartCount), if one exists.
async fn controller_pod(pods: &Api<Pod>) -> Result<Option<(String, i32)>, kube::Error> {
    let list = pods.list(&Default::default()).await?;
    Ok(list
        .items
        .iter()
        .filter(|p| {
            p.metadata
                .name
                .as_deref()
                .unwrap_or("")
                .starts_with(CONTROLLER_POD_PREFIX)
        })
        .map(|p| {
            let restarts = p
                .status
                .as_ref()
                .and_then(|s| s.container_statuses.as_ref())
                .map(|cs| cs.iter().map(|c| c.restart_count).sum())
                .unwrap_or(0);
            (p.metadata.name.clone().unwrap_or_default(), restarts)
        })
        .next())
}

async fn lease_transitions(leases: &Api<Lease>) -> Result<i32, kube::Error> {
    Ok(leases
        .get_opt(LEASE_NAME)
        .await?
        .and_then(|l| l.spec)
        .and_then(|s| s.lease_transitions)
        .unwrap_or(0))
}

/// Controller logs: the CURRENT container's log is required (retried through
/// post-flap apiserver blips — an empty string here would make the EMFILE
/// assertion vacuously pass), the PREVIOUS instance's log is best-effort (it
/// errors when the container never restarted; a by-design abdication restart
/// must not hide an EMFILE line when it exists).
async fn controller_logs(pods: &Api<Pod>, pod: &str) -> anyhow::Result<String> {
    let current = wait_until(
        "controller current-container logs are readable",
        default_timeout(),
        poll_interval(),
        || async {
            let chunk = pods.logs(pod, &LogParams::default()).await?;
            // The controller logs its startup banner immediately; an empty
            // body means kubelet is still wiring the log stream — retry.
            Ok((!chunk.is_empty()).then_some(chunk))
        },
    )
    .await?;
    let mut all = current;
    if let Ok(prev) = pods
        .logs(
            pod,
            &LogParams {
                previous: true,
                ..Default::default()
            },
        )
        .await
    {
        all.push('\n');
        all.push_str(&prev);
    }
    Ok(all)
}
