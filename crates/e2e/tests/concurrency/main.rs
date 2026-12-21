//! Per-repository mover-Job concurrency: the admission gate, end to end.
//!
//! The feature is "a repository's `spec.concurrency.maxConcurrentJobs` bounds how
//! many mover Jobs read/write it at once, restores excepted". Every claim in that
//! sentence is a whole-pipeline claim — CRD field → resolver → gate → Job
//! creation → status condition → the run still finishing — so it gets a
//! whole-pipeline test rather than only unit coverage of the decision table
//! (which `crates/controller/src/pool.rs` already owns exhaustively).
//!
//! **These scenarios need slow movers.** A real backup over the harness's few
//! files finishes in well under a second, so an uninstrumented run has no window
//! in which two Jobs could even overlap — a cap of 1 would "pass" against a
//! controller that ignored the cap entirely. `kopiur_e2e::slow_mover` swaps the
//! operator's mover image for a sleep-wrapper so each backup holds its slot for a
//! window the scenario chooses; see that module for the restore contract. Because
//! the fixture RESHAPES THE RUNNING OPERATOR (a Deployment rollout), and scenario
//! 4 additionally patches the controller's env, this file owns its own CI shard.
//!
//! The scenarios:
//!
//! 1. `a_repository_cap_serializes_its_backups` — cap 1, two backups: never two
//!    live at once, the loser surfaces `RepositorySlotAvailable=False`, BOTH
//!    still succeed with a real kopia snapshot, and the loser's condition heals
//!    to `True` once it runs (the heal-ordering regression).
//! 2. `a_restore_is_never_queued_behind_backups` — cap 1 with a backup holding
//!    the slot: a Restore gets its Job immediately while a further backup parks,
//!    and the restore completes.
//!    2b. `a_running_restore_holds_the_slot_and_a_backup_queues_behind_it` — the
//!    OTHER direction, and the one the pool cap is actually sold on: a slow
//!    restore holds the only slot, a backup created against it parks with
//!    `WaitingForSlot`, the two pooled Jobs are never both live, and the backup
//!    still succeeds (with its park healed) once the restore finishes.
//! 3. `an_uncapped_repository_never_grows_the_slot_condition` — the default
//!    install must be indistinguishable from a build without the feature.
//! 4. `the_env_backstop_serializes_across_repositories` —
//!    `KOPIUR_MAX_CONCURRENT_JOBS=1` bounds the pool across DIFFERENT
//!    repositories, which no per-repository cap can do.
//! 5. `replace_cancels_the_running_backup_and_its_victim_is_breaker_exempt` —
//!    `concurrencyPolicy: Replace` on an UNCAPPED repository: a genuinely
//!    `Running` run is cancelled by the next slot, the replacement still backs
//!    something up, and the cancellation sails through a mass-deletion breaker
//!    that is DEMONSTRABLY firing at that moment (a decoy wave of manifest-owning
//!    Snapshots is held on the same repository throughout) — the
//!    `pruned-by: replaced-run` operator-prune exemption.
//!
//! 6. `a_verify_cap_serializes_verifications_across_policies` (#892) —
//!    `maxConcurrentVerifyJobs: 1` with two policies on one repository: never
//!    two live verify Jobs, the waiting policy shows `VerificationQueued=True`,
//!    both still stamp `lastVerified`, and the condition heals once nothing
//!    waits.
//!
//! Scenario 5 lives here rather than beside the other schedule scenarios
//! because it needs the same slow-mover fixture (a real backup finishes long
//! before the next cron slot, so there would be nothing to replace) and
//! therefore the same shard.

#![cfg(all(unix, feature = "e2e"))]

use kopiur_e2e::common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::events::v1::Event;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client};

use kopiur_api::{Repository, Restore, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kopiur_e2e::slow_mover::{MoverOp, SlowMover, with_slow_mover_config};
use kopiur_e2e::{E2E_NAMESPACE, Need, World, wait, wait_until};

use common::*;

mod env_backstop;
mod replace;
mod repository_cap;
mod restore_priority;
mod verify_cap;

/// Env carrying the CLUSTER-WIDE pooled-mover-Job backstop
/// (`crate::config::MAX_CONCURRENT_JOBS_ENV`). Spelled as a literal rather than
/// imported: the e2e crate does not depend on the controller crate, so a rename
/// there must fail an e2e run loudly instead of silently testing nothing.
const MAX_CONCURRENT_JOBS_ENV: &str = "KOPIUR_MAX_CONCURRENT_JOBS";

/// The condition the gate writes on a queued run.
const SLOT_CONDITION: &str = "RepositorySlotAvailable";

/// How long each slow backup holds its slot. Long enough that a 1s poll cannot
/// miss the queued window, short enough that two serialized runs plus the
/// fixture's two Deployment rollouts fit comfortably inside a shard.
const BACKUP_DELAY: Duration = Duration::from_secs(45);

/// Poll cadence for the "never two live at once" invariant. A real violation
/// would persist for a whole mover's lifetime (tens of seconds), so 1s cannot
/// slip past one.
const INVARIANT_POLL: Duration = Duration::from_secs(1);

// --- shared plumbing ---------------------------------------------------------

/// Whether a mover `Job` is TERMINAL, by the OPERATOR's rule
/// (`io::mover_job_terminal`, which its pool and verify counts use):
/// `Complete` or `Failed` = True, **or** `status.succeeded >= 1`. Spelled here
/// for the same reason the env name is.
///
/// The count fallback is not optional. The Job controller records the
/// succeeded pod first and adds `Complete` in a later status write
/// (`SuccessCriteriaMet` comes in between). The operator already treats the
/// Job as finished in that gap and admits the next one, so a check on the
/// conditions alone sees two "live" Jobs and reports a cap violation that did
/// not happen.
fn job_is_terminal(job: &Job) -> bool {
    let Some(status) = job.status.as_ref() else {
        return false;
    };
    let by_condition = status.conditions.as_ref().is_some_and(|cs| {
        cs.iter()
            .any(|c| (c.type_ == "Complete" || c.type_ == "Failed") && c.status == "True")
    });
    by_condition || status.succeeded.unwrap_or(0) >= 1
}

/// How many of `names` currently have a LIVE (existing, non-terminal) mover Job.
///
/// A backup's mover Job is named after its `Snapshot` and a direct restore's
/// after its `Restore` whenever that name fits 57 characters (a longer one is
/// cut short and hashed, #887). Every name these scenarios use is far shorter,
/// so here the CR name IS the Job name — no label arithmetic, and nothing
/// another scenario creates can be miscounted as ours. Do not pass a name
/// over 57 characters: its Job would not be found and would count as not live.
async fn live_jobs(jobs: &Api<Job>, names: &[&str]) -> Result<usize, kube::Error> {
    let mut live = 0;
    for n in names {
        if let Some(j) = jobs.get_opt(n).await?
            && !job_is_terminal(&j)
        {
            live += 1;
        }
    }
    Ok(live)
}

/// The `status` of one of a CR's conditions (`None` = the condition is absent, a
/// distinction several scenarios here turn on), keeping an API error DISTINCT
/// from an absent condition.
///
/// The distinction matters in exactly one direction. A never-`True` invariant
/// read through the lossy [`condition_status`] can only be WEAKENED by a
/// transient apiserver blip — a missed poll, and the states involved persist for
/// many polls. A must-be-`True` invariant read the same way would see the blip as
/// a violation and fail the run for it, so those callers use this form and skip
/// the poll on `Err` instead.
async fn condition_status_checked<K>(
    api: &Api<K>,
    name: &str,
    type_: &str,
) -> Result<Option<String>, kube::Error>
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    let Some(obj) = api.get_opt(name).await? else {
        return Ok(None);
    };
    let status = serde_json::to_value(&obj)
        .ok()
        .and_then(|v| v.get("status").cloned())
        .unwrap_or(serde_json::Value::Null);
    Ok(status
        .get("conditions")
        .and_then(|c| c.as_array())
        .and_then(|a| {
            a.iter()
                .find(|c| c.get("type").and_then(|t| t.as_str()) == Some(type_))
        })
        .and_then(|c| c.get("status").and_then(|s| s.as_str()))
        .map(str::to_string))
}

/// [`condition_status_checked`] with an API error folded into "absent" — the
/// best-effort form the never-`True` invariants and the uncapped scenario use.
async fn condition_status<K>(api: &Api<K>, name: &str, type_: &str) -> Option<String>
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    condition_status_checked(api, name, type_).await.ok()?
}

/// [`condition_status`] for the gate's own condition — the one the first three
/// scenarios read on nearly every poll.
async fn slot_condition_status<K>(api: &Api<K>, name: &str) -> Option<String>
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + serde::Serialize + std::fmt::Debug,
    <K as kube::Resource>::DynamicType: Default,
{
    condition_status(api, name, SLOT_CONDITION).await
}

/// Create a namespaced filesystem `Repository` over `subpath` with an optional
/// per-repository pool cap, and wait for it to be Ready.
async fn ensure_capped_repo(client: &Client, name: &str, subpath: &str, cap: Option<u32>) {
    ensure_repo(client, subpath).await;
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let extra = match cap {
        Some(n) => serde_json::json!({ "concurrency": { "maxConcurrentJobs": n } }),
        None => serde_json::json!({}),
    };
    create_idempotent(
        &repos,
        &cr(repository_json(name, subpath, extra)),
        "create Repository",
    )
    .await;
    // Read back and assert the cap LANDED. A field pruned by a stale CRD schema
    // (or a `{"spec": ...}` wrapper swallowed by merge_spec) would leave this
    // scenario proving nothing, and it would fail minutes later as "the gate
    // does not work" rather than "the field never reached the CR".
    let created = repos.get(name).await.expect("read back the Repository");
    let got = created
        .spec
        .concurrency
        .as_ref()
        .and_then(|c| c.max_concurrent_jobs);
    assert_eq!(
        got, cap,
        "spec.concurrency.maxConcurrentJobs must land on {name}, got {got:?}"
    );
    wait_phase(&repos, name, "Ready").await.expect("repo Ready");
}

/// Create a `SnapshotPolicy` over `repo` (idempotent).
async fn ensure_policy(client: &Client, policy: &str, repo: &str) {
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    create_idempotent(
        &policies,
        &cr(snapshot_policy_json(
            E2E_NAMESPACE,
            policy,
            "Repository",
            repo,
            serde_json::json!({ "identity": { "username": policy, "hostname": "e2e" } }),
        )),
        "create SnapshotPolicy",
    )
    .await;
}

/// Create a `Snapshot` for `policy` (idempotent).
async fn create_backup(backups: &Api<Snapshot>, name: &str, policy: &str) {
    create_idempotent(
        backups,
        &cr(snapshot_json(
            E2E_NAMESPACE,
            name,
            policy,
            serde_json::json!({}),
        )),
        "create Snapshot",
    )
    .await;
}

/// Assert a `Snapshot` succeeded AND owns a real kopia manifest — the difference
/// between "the queue drained" and "the queued run actually backed anything up".
async fn assert_real_snapshot(backups: &Api<Snapshot>, name: &str) -> anyhow::Result<()> {
    wait_phase(backups, name, "Succeeded").await?;
    let s = status_json(backups, name).await;
    let id = s["snapshot"]["kopiaSnapshotID"].as_str().unwrap_or("");
    anyhow::ensure!(
        !id.is_empty(),
        "{name} must own a real kopia snapshot after being admitted, got {:?}",
        s["snapshot"]
    );
    Ok(())
}

/// Patch the controller Deployment's [`MAX_CONCURRENT_JOBS_ENV`] and wait for the
/// rollout, so the only running controller pod carries `value`. `"0"` restores
/// the chart default (uncapped). Same discipline as
/// `mass_deletion::set_delete_job_cap`: strategic-merge on the container by name
/// so the env entry the chart always renders is UPDATED rather than duplicated.
async fn set_global_job_cap(client: &Client, value: &str) -> anyhow::Result<()> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    api.patch(
        kopiur_e2e::consts::CONTROLLER_DEPLOYMENT,
        &PatchParams::default(),
        &Patch::Strategic(serde_json::json!({
            "spec": { "template": { "spec": { "containers": [
                { "name": kopiur_e2e::consts::CONTROLLER_CONTAINER,
                  "env": [ { "name": MAX_CONCURRENT_JOBS_ENV, "value": value } ] }
            ]}}}
        })),
    )
    .await?;
    wait::deployment_ready(
        client,
        E2E_NAMESPACE,
        kopiur_e2e::consts::CONTROLLER_DEPLOYMENT,
    )
    .await
}

/// Best-effort teardown so a rerun of the shard starts clean.
async fn cleanup(client: &Client, repos: &[&str], policies: &[&str], backups: &[&str]) {
    let b: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    for n in backups {
        let _ = b.delete(n, &DeleteParams::default()).await;
    }
    let p: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    for n in policies {
        let _ = p.delete(n, &DeleteParams::default()).await;
    }
    let r: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    for n in repos {
        let _ = r.delete(n, &DeleteParams::default()).await;
    }
}
