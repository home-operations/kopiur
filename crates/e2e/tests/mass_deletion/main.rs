//! e2e: mass-deletion protection — the schedule-cascade guard, the mass-deletion
//! circuit breaker, AND the per-repository BATCH delete dispatcher against a live
//! operator (M4a wiring, M4b proof, M5b batch-dispatcher proof).
//!
//! Scenarios 1-3 prove the guard/breaker end-to-end and guard the ORIGINAL INCIDENT
//! (a schedule delete cascading into ~600 kopia snapshot deletions):
//!
//! 1. `schedule_cascade_delete_leaves_kopia_intact_and_recatalogs` — THE incident's
//!    regression guard. Deleting a `SnapshotSchedule` whose `onScheduleDelete` is the
//!    safe-default `Retain` removes the produced `Snapshot` CRs but keeps their kopia
//!    snapshots (no delete Jobs, unchanged kopia count), fires one
//!    `SnapshotRetainedOnScheduleDelete` Warning per CR, and the catalog rediscovers
//!    them as `origin: discovered` rows.
//! 2. `mass_deletion_breaker_holds_and_ack_drains` — a wave of external destructive
//!    deletions at/over the repository threshold is HELD (`DeletionHeld=True` /
//!    `MassDeletionBreaker`, repo `MassDeletionHeld=True`, no kopia data touched) until
//!    the `allow-mass-deletion` ack drains it (then the kopia snapshots are really
//!    deleted); a sub-threshold single delete afterwards is never held.
//! 3. `retention_prune_not_held_by_breaker` — operator GFS prunes bypass the breaker
//!    even at an aggressive threshold: the excess CRs (and their kopia snapshots) are
//!    pruned WITHOUT ever surfacing `DeletionHeld`.
//!
//! Scenarios 5-8 (M5b) prove the M5a per-repository BATCH delete dispatcher, which
//! replaced the per-CR `{name}-delete` Job with one repository-scoped
//! `SnapshotDeleteBatch` mover Job per accumulation window. These LIST batch Jobs by
//! the op label + managed-by and read the `delete-members` UID annotation to prove the
//! wire behavior (batch-of-1 unification, no-overlap concurrency, the concurrency
//! throttle, and outage retry) — not just the drained OUTCOME scenarios 1-3 assert:
//!
//! 5. `single_snapshot_delete_still_releases` — one manual delete makes exactly one
//!    batch Job whose members are exactly that CR's UID; the CR drains, kopia -1.
//! 6. `concurrent_batches_do_not_overlap` — two disjoint delete waves make two
//!    disjoint batch Jobs, and with the DEFAULT `maxConcurrentDeleteJobs` (1) the
//!    second never starts while the first runs (#477: single-flight per repository,
//!    held open with the slow-mover fixture); all drain, kopia -5.
//! 7. `throttle_caps_concurrent_batch_jobs` — with `KOPIUR_MAX_CONCURRENT_DELETE_JOBS=1`
//!    on the operator Deployment, at most one live batch Job exists at any instant;
//!    both waves still drain. Restores the env (rollout wait) even on failure.
//! 8. `batch_delete_retries_after_repo_outage` — with the repo backend broken (its dir
//!    flipped read-only), the batch Job fails, is reaped, and refires (≥2 distinct Job
//!    generations) while NO finalizer releases; restoring writability drains all + the
//!    kopia snapshots are really deleted. Fail-safe under outage + convergence after.
//!
//! 10. `raised_delete_cap_allows_overlapping_batches` — `spec.concurrency
//!     .maxConcurrentDeleteJobs: 2` lets the second wave run WHILE the first does,
//!     and never more than two; the field really raises the per-repository cap.
//! 11. `snapdel_jobs_mount_the_persistent_repository_cache` — #582: a repository with
//!     `moverDefaults.cache.mode: Persistent` gives its batch delete Jobs a dedicated,
//!     Repository-owned warm cache PVC (reused across waves) instead of an emptyDir.
//!
//! Scenarios 1-3 assert OUTCOMES (CRs drained, kopia counts, conditions/events); 5-8
//! additionally assert the batch Job wire shape (op label, `delete-members`).
//!
//! Scenario 9 (the final-review flagship counterexample) proves the count-vs-fire
//! polarity: a breaker-exempt operator PRUNE firing on a repository whose external wave
//! is HELD must NOT sweep the held members into its own batch:
//!
//! 9. `held_wave_not_swept_by_concurrent_prune` — repo threshold 2, an aggressive
//!    (`keepLatest: 1`) scheduled policy pruning continuously, and 3 HELD manual
//!    externals on the SAME repo. While GFS prunes ≥2 scheduled snapshots (real batch
//!    Jobs firing on the repo), the 3 held manuals must stay terminating + never drain,
//!    then drain (kopia -3) only once acked — the fire set excludes held externals even
//!    when a prune's batch is running.
//!
//! Gated by `#[cfg(feature = "e2e")]` + `#[ignore]`; skip gracefully off-cluster.

#![cfg(all(unix, feature = "e2e"))]

// `common` is shared by every e2e binary; from `tests/<bin>/main.rs` it sits one
// directory up.
#[path = "../common/mod.rs"]
mod common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::{Api, Client, Resource, ResourceExt};

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::api::events::v1::Event as EventsV1;

use kopiur_api::consts::{
    ALLOW_MASS_DELETION_ANNOTATION, CONFIG_LABEL, MANAGED_BY_LABEL, MANAGED_BY_VALUE,
    MASS_DELETION_HELD_CONDITION, OP_LABEL, ORIGIN_LABEL, PRUNED_BY_ANNOTATION,
    REPOSITORY_UID_LABEL, SCHEDULE_LABEL, SNAPSHOT_CLEANUP_FINALIZER,
};
use kopiur_api::{Repository, Snapshot, SnapshotPolicy, SnapshotSchedule};
use kopiur_e2e::slow_mover::{MoverOp, SlowMover, with_slow_mover_config};
use kopiur_e2e::{
    E2E_NAMESPACE, Need, World, builders, consts as e2e_consts, default_timeout, poll_interval,
    wait, wait_until,
};

use common::{
    cr, ensure_repo, observed_snapshot_count, repository_json, snapshot_json, snapshot_policy_json,
    status_json, wait_condition, wait_phase,
};
// The controller Deployment/container names moved to `kopiur_e2e::consts`
// (imported below) once a third suite needed them.
use e2e_consts::{CONTROLLER_CONTAINER, CONTROLLER_DEPLOYMENT};

mod batch_jobs;
mod batch_overlap;
mod breaker;
mod cascade_interplay;
mod hold_release;
mod outage_retry;
mod policy_cascade;
mod schedule_cascade;

// --- Batch-dispatcher wire contract (M5a) -------------------------------------
// The batch-delete Job's op-label VALUE and its member-UID annotation are defined in
// the controller crate (`crate::consts::{OP_SNAPSHOT_DELETE_BATCH, DELETE_MEMBERS_ANNOTATION}`),
// which the e2e crate does not depend on. Mirror them here as DELIBERATE literals — the
// same pattern `common::WORK_SPEC_ENV` uses for the controller↔mover work-spec env: an
// accidental rename in the controller must fail THIS suite at runtime (the label/annotation
// are a wire contract these scenarios read). The label KEY (`OP_LABEL`), `MANAGED_BY_*`, and
// `SNAPSHOT_CLEANUP_FINALIZER` are shared via `kopiur_api::consts` and imported above.
const OP_SNAPSHOT_DELETE_BATCH: &str = "snapshot-delete-batch";
const DELETE_MEMBERS_ANNOTATION: &str = "kopiur.home-operations.com/delete-members";

// --- shared helpers ----------------------------------------------------------

/// True when a `Snapshot`'s live status carries `DeletionHeld=True` — the mark the
/// mass-deletion breaker leaves. Used both to assert a wave IS held and (negated) to
/// prove operator prunes are NEVER held.
fn snapshot_is_held(snap: &Snapshot) -> bool {
    let v = serde_json::to_value(snap).unwrap_or_default();
    v.pointer("/status/conditions")
        .and_then(|c| c.as_array())
        .is_some_and(|a| {
            a.iter().any(|c| {
                c.get("type").and_then(|t| t.as_str()) == Some("DeletionHeld")
                    && c.get("status").and_then(|s| s.as_str()) == Some("True")
            })
        })
}

/// Whether a `SnapshotRetainedOnScheduleDelete`-style Warning `Event` (by `reason`)
/// exists for the `Snapshot` named `snap_name`. The controller publishes
/// `events.k8s.io/v1` Events (kube-runtime 4.0 `Recorder`), whose involved object is
/// `regarding`. Matched by reason + regarding kind/name — the event outlives the
/// deleted CR, so it is still queryable after the finalizer released.
async fn snapshot_warning_event_exists(
    client: &Client,
    ns: &str,
    snap_name: &str,
    reason: &str,
) -> bool {
    let events: Api<EventsV1> = Api::namespaced(client.clone(), ns);
    let list = match events.list(&ListParams::default()).await {
        Ok(l) => l,
        Err(_) => return false,
    };
    list.items.iter().any(|e| {
        e.reason.as_deref() == Some(reason)
            && e.regarding.as_ref().is_some_and(|r| {
                r.kind.as_deref() == Some("Snapshot") && r.name.as_deref() == Some(snap_name)
            })
    })
}

/// The RFC3339 value the operator surfaced in a `DeletionHeld` message's ack command
/// (`…allow-mass-deletion="<value>"…`) — the newest pending `deletionTimestamp` for
/// the repository, to copy verbatim into the repository annotation.
fn parse_ack_value(msg: &str) -> Option<String> {
    let needle = format!("{ALLOW_MASS_DELETION_ANNOTATION}=\"");
    let start = msg.find(&needle)? + needle.len();
    let rest = &msg[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// A `SnapshotSchedule` firing `policy` on `cron` (with `runOnCreate`), default
/// deletion semantics (NO `spec.deletion` → `onScheduleDelete: Retain`).
fn schedule_json(name: &str, policy: &str, cron: &str) -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotSchedule",
        "metadata": { "name": name, "namespace": E2E_NAMESPACE },
        "spec": {
            "policyRef": { "name": policy },
            "schedule": { "cron": cron, "runOnCreate": true }
        }
    })
}

// --- Batch-dispatcher helpers (scenarios 5-8) ---------------------------------

/// Terminal (or not) state of a batch delete Job, mirroring the controller's
/// `job_terminal_state` (a `Complete`/`Failed`=True condition, else the succeeded
/// count) so the tests classify a Job exactly as the dispatcher does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchJobState {
    Live,
    Succeeded,
    Failed,
}

fn batch_job_state(job: &Job) -> BatchJobState {
    let status = job.status.as_ref();
    if let Some(conds) = status.and_then(|s| s.conditions.as_ref()) {
        for c in conds {
            if c.status == "True" && c.type_ == "Complete" {
                return BatchJobState::Succeeded;
            }
            if c.status == "True" && c.type_ == "Failed" {
                return BatchJobState::Failed;
            }
        }
    }
    if status.and_then(|s| s.succeeded).unwrap_or(0) >= 1 {
        return BatchJobState::Succeeded;
    }
    BatchJobState::Live
}

/// The member `Snapshot` UIDs a batch Job covers, from its comma-joined
/// `delete-members` annotation (the dispatcher's single source of truth).
fn batch_members(job: &Job) -> BTreeSet<String> {
    job.annotations()
        .get(DELETE_MEMBERS_ANNOTATION)
        .map(|v| {
            v.split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// LIST every kopiur-managed batch delete Job in the operator namespace (op label +
/// managed-by). Scenarios narrow to "their" repository by member-UID intersection
/// (each scenario has an isolated repo + its own snapshots), which is equivalent to
/// the dispatcher's repo-hash label filter without reproducing the internal hash.
async fn list_batch_jobs(jobs: &Api<Job>) -> Vec<Job> {
    let selector =
        format!("{MANAGED_BY_LABEL}={MANAGED_BY_VALUE},{OP_LABEL}={OP_SNAPSHOT_DELETE_BATCH}");
    jobs.list(&ListParams::default().labels(&selector))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
}

/// The batch Jobs whose members are all within `mine` (this scenario's snapshot
/// UIDs) — i.e. this repository's batch Jobs. A Job with any foreign member is
/// skipped (belongs to another scenario), so a leftover from an earlier scenario
/// can never be miscounted here.
async fn my_batch_jobs(jobs: &Api<Job>, mine: &BTreeSet<String>) -> Vec<Job> {
    list_batch_jobs(jobs)
        .await
        .into_iter()
        .filter(|j| {
            let m = batch_members(j);
            !m.is_empty() && m.is_subset(mine)
        })
        .collect()
}

/// Poll until a kopiur batch Job whose members are EXACTLY `target` appears,
/// returning it. Result-returning so a must-restore scenario can `?`-propagate.
async fn find_batch_with_members(
    jobs: &Api<Job>,
    target: &BTreeSet<String>,
) -> anyhow::Result<Job> {
    wait_until(
        &format!("batch Job with members {target:?} appears"),
        default_timeout(),
        poll_interval(),
        || {
            let jobs = jobs.clone();
            let target = target.clone();
            async move {
                let js = list_batch_jobs(&jobs).await;
                Ok(js.into_iter().find(|j| batch_members(j) == target))
            }
        },
    )
    .await
}

/// A `Snapshot`'s `metadata.uid` (once created). Panics if absent — every persisted
/// object has one.
async fn snapshot_uid(backups: &Api<Snapshot>, name: &str) -> String {
    backups
        .get(name)
        .await
        .unwrap_or_else(|e| panic!("get Snapshot {name}: {e}"))
        .uid()
        .unwrap_or_else(|| panic!("Snapshot {name} must have a uid"))
}

/// Create `count` manual `Snapshot`s (origin manual, `deletionPolicy: Delete`) from
/// `names`, wait each Succeeded, and return their UIDs as a set. Deletion of any of
/// these flows through the batch dispatcher (policy `Delete` + a recorded kopia id).
async fn seed_manual_snapshots(
    backups: &Api<Snapshot>,
    policy: &str,
    names: &[&str],
) -> BTreeSet<String> {
    for n in names {
        backups
            .create(
                &PostParams::default(),
                &cr(snapshot_json(
                    E2E_NAMESPACE,
                    n,
                    policy,
                    serde_json::json!({ "deletionPolicy": "Delete" }),
                )),
            )
            .await
            .unwrap_or_else(|e| panic!("create manual Snapshot {n}: {e}"));
    }
    let mut uids = BTreeSet::new();
    for n in names {
        wait_phase(backups, n, "Succeeded")
            .await
            .unwrap_or_else(|e| panic!("manual Snapshot {n} should reach Succeeded: {e}"));
        uids.insert(snapshot_uid(backups, n).await);
    }
    uids
}

/// Delete every named `Snapshot`, then wait until all of them show a
/// `deletionTimestamp` via the API — a settle so a loaded box can't let a delete
/// slip past a threshold/window check before it registers. Result-returning core so
/// the throttle scenario (whose env mutation must be restored even on failure) can
/// `?`-propagate instead of panicking past its restore.
async fn delete_snapshots_and_settle(
    backups: &Api<Snapshot>,
    names: &[&str],
) -> anyhow::Result<()> {
    for n in names {
        backups
            .delete(n, &DeleteParams::default())
            .await
            .map_err(|e| anyhow::anyhow!("delete Snapshot {n}: {e}"))?;
    }
    let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
    wait_until(
        "all deleted Snapshots show a deletionTimestamp",
        Duration::from_secs(60),
        poll_interval(),
        || {
            let backups = backups.clone();
            let names = names.clone();
            async move {
                for n in &names {
                    match backups.get_opt(n).await? {
                        // Already gone (drained faster than we polled) counts as settled.
                        None => continue,
                        Some(s) if s.meta().deletion_timestamp.is_some() => continue,
                        Some(_) => return Ok(None),
                    }
                }
                Ok(Some(()))
            }
        },
    )
    .await
    .map(|_| ())
}

/// Panicking wrapper over [`delete_snapshots_and_settle`] for the scenarios without a
/// must-restore mutation window.
async fn delete_and_settle(backups: &Api<Snapshot>, names: &[&str]) {
    delete_snapshots_and_settle(backups, names)
        .await
        .expect("delete + settle deletionTimestamps");
}

/// Wait until all named `Snapshot`s are gone from the API (their finalizers
/// released) within `timeout`.
async fn wait_all_drained(backups: &Api<Snapshot>, names: &[&str], timeout: Duration) {
    for n in names {
        wait_until(
            &format!("{n} drains (finalizer released)"),
            timeout,
            poll_interval(),
            || async { Ok(backups.get_opt(n).await?.is_none().then_some(())) },
        )
        .await
        .unwrap_or_else(|e| panic!("{n} must drain (batch delete releases its finalizer): {e}"));
    }
}

// --- Policy-cascade scenarios (feat/policy-cascade-adoption, M8) ----------------
// The SnapshotPolicy-deletion cascade is the sibling of the schedule-deletion cascade
// (scenario 1): deleting a `SnapshotPolicy` cascades onto the `Snapshot` CRs carrying
// its config label, governed by `spec.deletion.onPolicyDelete` (safe-default `Retain`,
// opt-in `Delete`). These prove the Retain cascade keeps kopia + re-catalogs (10), the
// `Delete` opt-in is breaker-gated WITHOUT wedging the policy finalizer (11), and a
// simultaneous schedule+policy delete drains cleanly to Retain (12).

/// This policy's config-labeled `Snapshot` children.
async fn config_children(backups: &Api<Snapshot>, policy: &str) -> Vec<Snapshot> {
    backups
        .list(&ListParams::default().labels(&format!("{CONFIG_LABEL}={policy}")))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
}

/// This repository's discovered rows (`origin=discovered` + the repository UID).
async fn repo_discovered_rows(backups: &Api<Snapshot>, repo_uid: &str) -> Vec<Snapshot> {
    backups
        .list(&ListParams::default().labels(&format!(
            "{ORIGIN_LABEL}=discovered,{REPOSITORY_UID_LABEL}={repo_uid}"
        )))
        .await
        .map(|l| l.items)
        .unwrap_or_default()
}
