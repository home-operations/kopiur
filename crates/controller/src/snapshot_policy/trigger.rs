//! The `spec.trigger.manual` GitOps trigger (#871), the pure half: the child
//! naming and shape, and [`trigger_plan`] — what one reconcile pass does about
//! the current token. The readiness gate and the prune hold derived from the
//! result live in [`super::trigger_gate`]; the IO (PVC expansion, the
//! server-side applies, the events) in [`super::trigger_mint`].
//!
//! **One run per token, frozen at its first mint.** A token's cells are the
//! policy's current (repository x source) cells the first time it can run;
//! their child names are recorded in `status.trigger.snapshots` (the manifest)
//! and never change for that token, so a PVC that starts matching later is not
//! part of it. Child names are deterministic (`<policy>-trigger-<h8>` plus the
//! schedule's fan-out suffixes), so minting is an idempotent server-side apply
//! across reconciles and replicas. Each child is created at most once per
//! token: only a never-observed child is applied; an observed one that
//! vanishes is recorded `Failed`, never re-created.
//!
//! **A run is named for its request, not its token value.** `<h8>` is the
//! head of the run's hash ([`run_hash`]), which covers the token, the policy's
//! UID and the run recorded before it. A value used before (`v1`, `v2`, then
//! `v1` again — an image-tag rollback) is therefore a new run with new names;
//! it can never adopt the Snapshots the earlier `v1` run left behind and read
//! `Succeeded` without taking a backup. The hash is recorded in
//! `status.trigger.hash` and read back from there for the rest of the run.
//!
//! **Terminal is pinned.** Once `Succeeded` or `Failed`, a token's phase never
//! changes: the plan is [`TriggerPlan::Idle`] for it, so retention pruning its
//! children later cannot rewrite history. A new token re-arms.

use chrono::{DateTime, Utc};
use kube::ResourceExt;
use sha2::{Digest, Sha256};

use kopiur_api::common::PolicyRef;
use kopiur_api::consts::{
    FANOUT_TOO_LARGE_REASON, NO_SOURCES_MATCHED_REASON, TRIGGER_SOURCES_INVALID_REASON,
    TRIGGER_TOKEN_ANNOTATION, TRIGGER_WAITING_FOR_POLICY_REASON,
};
use kopiur_api::expand::{ExpandedMember, MintCell, fanout_child_name_for, mint_cells};
use kopiur_api::snapshot::{SnapshotSourceTarget, SnapshotSpec};
use kopiur_api::snapshot_policy::{TriggerPhase, TriggerStatus};
use kopiur_api::{Origin, Snapshot, SnapshotPolicy};

use super::trigger_fold::{FoldInputs, fold_manifest};
use crate::consts::{CONFIG_LABEL, ORIGIN_LABEL};
use crate::snapshot_schedule::fanout_cap_exceeded;

/// The full lowercase hex SHA-256 of `token` — the run hash a build from
/// before `status.trigger.hash` used, kept so a run recorded without a hash
/// still finds its children ([`run_hash`]).
pub(crate) fn trigger_hash(token: &str) -> String {
    hex(Sha256::digest(token.as_bytes()).as_slice())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Lowercase hex SHA-256 over `parts`, each length-prefixed so no two
/// different part lists hash the same bytes.
fn sha256_hex(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hex(hasher.finalize().as_slice())
}

/// The hash of the run `token` requests on `policy` — the value of
/// [`TRIGGER_TOKEN_ANNOTATION`] on every child it mints, and (its first 8
/// characters) the hash segment of their names.
///
/// * Recorded for this token with a hash ⇒ that hash, verbatim: a run keeps
///   its names for as long as it is the recorded one.
/// * Recorded for this token without one (a pre-hash build wrote it) ⇒
///   [`trigger_hash`], the names that build gave its children.
/// * Not recorded yet (a new request) ⇒ a hash over the token, the policy's
///   UID and the PREVIOUS recorded run (its token and `requestedAt`). The UID
///   keeps a re-created policy from adopting the Snapshots its predecessor
///   retained; the previous run keeps a value used before from adopting the
///   Snapshots of its earlier use.
///
/// A new request's hash is a pure function of what is stored, so every pass
/// before its first status write derives the same one — minting stays an
/// idempotent apply even when that write is retried or the cache lags.
pub(crate) fn run_hash(policy: &SnapshotPolicy, token: &str) -> String {
    let stored = policy.status.as_ref().and_then(|s| s.trigger.as_ref());
    let recorded = stored.filter(|r| r.manual.as_deref() == Some(token));
    match (recorded, recorded.and_then(|r| r.hash.as_deref())) {
        (Some(_), Some(hash)) => hash.to_string(),
        (Some(_), None) => trigger_hash(token),
        (None, _) => sha256_hex(&[
            token,
            &policy.uid().unwrap_or_default(),
            stored.and_then(|p| p.manual.as_deref()).unwrap_or_default(),
            stored
                .and_then(|p| p.requested_at.as_deref())
                .unwrap_or_default(),
        ]),
    }
}

/// The marker between the policy name and the token hash in a child name.
const TRIGGER_MARKER: &str = "-trigger-";
/// The DNS-subdomain bound on an object name.
const MAX_OBJECT_NAME: usize = 253;

/// The per-run base name, `<policy>-trigger-<run_hash[..8]>` — the
/// trigger's counterpart of the schedule's `<schedule>-<slot>`. The policy
/// segment is clipped so the base stays a valid object name for any policy
/// name; the hash segment never is.
pub(super) fn trigger_base_name(policy: &SnapshotPolicy, token: &str) -> String {
    let hash = run_hash(policy, token);
    let room = MAX_OBJECT_NAME - TRIGGER_MARKER.len() - 8;
    let name = policy.name_any();
    let head = kopiur_api::recorded::truncate_utf8(&name, room).trim_end_matches('-');
    format!("{head}{TRIGGER_MARKER}{}", &hash[..8])
}

/// The deterministic child name for `cell` under `token`: the bare
/// [`trigger_base_name`] for a single-repo single-source policy, otherwise the
/// base plus the SAME `-pvc-…` / `-repo-…` fan-out suffixes a scheduled slot
/// uses ([`fanout_child_name_for`]). At most 253 characters; a fan-out name is
/// at most 63.
pub(crate) fn trigger_child_name(policy: &SnapshotPolicy, token: &str, cell: &MintCell) -> String {
    let base = trigger_base_name(policy, token);
    let member = cell.source.as_ref().map(|s| match &s.target {
        SnapshotSourceTarget::Pvc(p) => (p.namespace.as_str(), p.name.as_str()),
    });
    match (member, cell.repository.as_ref()) {
        (None, None) => base,
        (member, repo) => {
            fanout_child_name_for(&base, &policy.namespace().unwrap_or_default(), member, repo)
        }
    }
}

/// The cells one token mints: [`mint_cells`] over the token's base name (the
/// schedule's exact cross product and pins), named by [`trigger_child_name`].
/// `members` is `expand_sources` over the same base name.
pub(super) fn trigger_cells(
    policy: &SnapshotPolicy,
    token: &str,
    members: Option<Vec<ExpandedMember>>,
) -> Vec<MintCell> {
    mint_cells(policy, &trigger_base_name(policy, token), members)
        .into_iter()
        .map(|mut cell| {
            cell.name = trigger_child_name(policy, token, &cell);
            cell
        })
        .collect()
}

/// **Pure.** The `Snapshot` a token mints for `cell`, mirroring a scheduled
/// child: `origin: manual` and the policy's config label (so the policy's
/// child LIST and the run-outcome fold see it), the run's hash as its
/// [`TRIGGER_TOKEN_ANNOTATION`] (so `countedRuns: ScheduledAndTriggered` counts
/// it), the policy's `defaultDeletionPolicy` (stamped before admission, or the
/// webhook would apply its origin default). No `onScheduleDelete`: no
/// schedule owns it.
///
/// **No ownerRef, deliberately** — exactly like `kubectl kopiur snapshot now`.
/// Any ownerRef (controller or not) hands the child to Kubernetes garbage
/// collection: a foreground policy delete (`--cascade=foreground`, Argo CD's
/// default prune) or a force-removed policy finalizer would then delete it
/// UNSTAMPED, and its finalizer would delete the kopia snapshot under the
/// produced `Delete` default, bypassing `onPolicyDelete: Retain`. The policy
/// deletion cascade reaches these children by config label + origin instead.
pub(super) fn trigger_child(policy: &SnapshotPolicy, token: &str, cell: &MintCell) -> Snapshot {
    let policy_name = policy.name_any();
    let mut child = Snapshot::new(
        &cell.name,
        SnapshotSpec {
            repository: cell.repository.clone(),
            source: cell.source.clone(),
            policy_ref: Some(PolicyRef {
                name: policy_name.clone(),
                namespace: None,
            }),
            tags: None,
            failure_policy: None,
            deletion_policy: policy.spec.default_deletion_policy,
            on_schedule_delete: None,
            pin: false,
            mover: None,
            description: None,
        },
    );
    let labels = std::collections::BTreeMap::from([
        (
            ORIGIN_LABEL.to_string(),
            Origin::Manual.label_value().to_string(),
        ),
        (CONFIG_LABEL.to_string(), policy_name),
    ]);
    child.metadata = crate::io::child_meta(
        &cell.name,
        &policy.namespace().unwrap_or_default(),
        labels,
        None,
    );
    child.metadata.annotations = Some(std::collections::BTreeMap::from([(
        TRIGGER_TOKEN_ANNOTATION.to_string(),
        run_hash(policy, token),
    )]));
    child
}

/// What one pass does about `spec.trigger.manual`. Every arm but `Idle`
/// carries the `status.trigger` to write.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum TriggerPlan {
    /// No token, or the recorded token is terminal: write nothing, so
    /// `status.trigger` stays as history.
    Idle,
    /// Apply these cells' children (a new token, a `Pending` token that can
    /// now run, or manifest children that went missing), then write `status`.
    Mint {
        cells: Vec<MintCell>,
        status: TriggerStatus,
    },
    /// `Pending`, nothing to apply: the policy cannot run, matches no sources,
    /// or every unminted cell waits for an in-flight run.
    Wait { status: TriggerStatus },
    /// Children exist and nothing needs applying: the phase is folded from
    /// the manifest children (`Running`, or terminal on this pass).
    Track { status: TriggerStatus },
    /// The token can never run — its cells exceed the fan-out cap — so it is
    /// `Failed` at once, before anything is created.
    Refused { status: TriggerStatus },
}

impl TriggerPlan {
    /// The `status.trigger` this plan writes (`None` for [`TriggerPlan::Idle`]).
    pub(super) fn status(&self) -> Option<&TriggerStatus> {
        match self {
            TriggerPlan::Idle => None,
            TriggerPlan::Mint { status, .. }
            | TriggerPlan::Wait { status }
            | TriggerPlan::Track { status }
            | TriggerPlan::Refused { status } => Some(status),
        }
    }
}

/// The current token and its recorded status, when that status is for this
/// same token.
pub(super) fn current_token(policy: &SnapshotPolicy) -> Option<(&str, Option<&TriggerStatus>)> {
    let token = policy.spec.trigger.as_ref()?.manual.as_deref()?;
    let recorded = policy
        .status
        .as_ref()
        .and_then(|s| s.trigger.as_ref())
        .filter(|r| r.manual.as_deref() == Some(token));
    Some((token, recorded))
}

/// Exhaustive over [`TriggerPhase`]: the token's run has started (its first
/// Snapshots exist or it already finished). `Pending`, an unreadable phase and
/// no phase have not.
pub(super) fn trigger_started(phase: Option<&TriggerPhase>) -> bool {
    match phase {
        Some(TriggerPhase::Running | TriggerPhase::Succeeded | TriggerPhase::Failed) => true,
        Some(TriggerPhase::Pending | TriggerPhase::Unknown(_)) | None => false,
    }
}

/// Exhaustive over [`TriggerPhase`]: the token's run failed.
pub(super) fn trigger_failed(phase: Option<&TriggerPhase>) -> bool {
    match phase {
        Some(TriggerPhase::Failed) => true,
        Some(
            TriggerPhase::Pending
            | TriggerPhase::Running
            | TriggerPhase::Succeeded
            | TriggerPhase::Unknown(_),
        )
        | None => false,
    }
}

/// Exhaustive over [`TriggerPhase`]: the token is waiting to start.
pub(super) fn trigger_pending(phase: Option<&TriggerPhase>) -> bool {
    match phase {
        Some(TriggerPhase::Pending) => true,
        Some(
            TriggerPhase::Running
            | TriggerPhase::Succeeded
            | TriggerPhase::Failed
            | TriggerPhase::Unknown(_),
        )
        | None => false,
    }
}

/// Whether `status` is terminal (pinned).
fn is_terminal(status: Option<&TriggerStatus>) -> bool {
    status
        .and_then(|s| s.phase.as_ref())
        .is_some_and(TriggerPhase::is_terminal)
}

/// Whether this pass needs the token's cells at all — a token is set and not
/// yet terminal. Lets the caller skip the PVC LIST otherwise.
pub(super) fn trigger_needs_cells(policy: &SnapshotPolicy) -> bool {
    current_token(policy).is_some_and(|(_, recorded)| !is_terminal(recorded))
}

/// **Pure.** What this pass does about the current `spec.trigger.manual`.
///
/// * `policy_runnable`: the policy is not suspended and EVERY repository it
///   targets is ready. Until then a fresh token waits `Pending`
///   ([`TRIGGER_WAITING_FOR_POLICY_REASON`]) and nothing is applied.
/// * `cells`: the token's cells over the policy's CURRENT sources
///   ([`trigger_cells`]). Read only to freeze the manifest of a fresh token and
///   to apply a manifest child that has never been observed (an observed one
///   that vanished is recorded `Failed` instead).
/// * `children`: every child of the policy (the CONFIG_LABEL LIST).
///
/// A fresh token with zero cells waits `Pending` / [`NO_SOURCES_MATCHED_REASON`]
/// (whether that holds `Ready` is `onNoSources`, decided by the gate). Over the
/// fan-out cap it is [`TriggerPlan::Refused`]. Otherwise the manifest is frozen
/// and each manifest child is folded into `status.trigger.children`
/// ([`fold_manifest`]): only a never-observed child is ever applied, and an
/// observed one that is deleted before it finished is recorded `Failed`. All
/// finished ⇒ `Succeeded`, or `Failed` if any failed.
pub(super) fn trigger_plan(
    policy: &SnapshotPolicy,
    policy_runnable: bool,
    cells: &[MintCell],
    children: &[Snapshot],
    now: DateTime<Utc>,
) -> TriggerPlan {
    let Some((token, recorded)) = current_token(policy) else {
        return TriggerPlan::Idle;
    };
    if is_terminal(recorded) {
        return TriggerPlan::Idle;
    }
    let mut status = recorded
        .cloned()
        .unwrap_or_else(|| fresh_status(policy, token, now));
    status.completed_at = None;
    if status.snapshots.is_empty() {
        if !policy_runnable {
            return TriggerPlan::Wait {
                status: pending(status, TRIGGER_WAITING_FOR_POLICY_REASON),
            };
        }
        if cells.is_empty() {
            return TriggerPlan::Wait {
                status: pending(status, NO_SOURCES_MATCHED_REASON),
            };
        }
        if fanout_cap_exceeded(cells.len(), 1) {
            status.phase = Some(TriggerPhase::Failed);
            status.reason = Some(FANOUT_TOO_LARGE_REASON.to_string());
            status.completed_at = Some(now.to_rfc3339());
            return TriggerPlan::Refused { status };
        }
        let mut names: Vec<String> = cells.iter().map(|c| c.name.clone()).collect();
        names.sort();
        status.snapshots = names;
    }
    let fold = fold_manifest(
        policy,
        &FoldInputs {
            token,
            status: &status,
            runnable: policy_runnable,
            cells,
            children,
        },
    );
    fold.into_plan(status, now)
}

/// **Pure.** [`trigger_plan`] over this pass's cell expansion, which may have
/// failed. A source-expansion error (`kopiur_api::expand::expand_sources`'s
/// `ValidationError`) is a permanent spec problem, not a transient one: failing
/// the whole policy pass on it would retry forever while the token stays
/// non-terminal, starving retention, verification and the status write. So it
/// refuses the token instead — `Failed` with
/// [`TRIGGER_SOURCES_INVALID_REASON`], nothing created — exactly like the
/// fan-out cap. A token that is absent or already terminal is `Idle`, as in
/// [`trigger_plan`].
pub(super) fn plan_for_expansion(
    policy: &SnapshotPolicy,
    policy_runnable: bool,
    cells: std::result::Result<Vec<MintCell>, String>,
    children: &[Snapshot],
    now: DateTime<Utc>,
) -> TriggerPlan {
    match cells {
        Ok(cells) => trigger_plan(policy, policy_runnable, &cells, children, now),
        Err(_) => {
            let Some((token, recorded)) = current_token(policy) else {
                return TriggerPlan::Idle;
            };
            if is_terminal(recorded) {
                return TriggerPlan::Idle;
            }
            let mut status = recorded
                .cloned()
                .unwrap_or_else(|| fresh_status(policy, token, now));
            status.phase = Some(TriggerPhase::Failed);
            status.reason = Some(TRIGGER_SOURCES_INVALID_REASON.to_string());
            status.completed_at = Some(now.to_rfc3339());
            TriggerPlan::Refused { status }
        }
    }
}

/// The `status.trigger` of a token seen for the first time: its run's hash
/// ([`run_hash`]) is recorded here, before anything is minted under it.
fn fresh_status(policy: &SnapshotPolicy, token: &str, now: DateTime<Utc>) -> TriggerStatus {
    TriggerStatus {
        manual: Some(token.to_string()),
        hash: Some(run_hash(policy, token)),
        requested_at: Some(now.to_rfc3339()),
        ..TriggerStatus::default()
    }
}

fn pending(mut status: TriggerStatus, reason: &str) -> TriggerStatus {
    status.phase = Some(TriggerPhase::Pending);
    status.reason = Some(reason.to_string());
    status
}

/// The `status.trigger` to write while the policy is parked (suspended, or no
/// repository ready) — those paths return before the child LIST. Only a token
/// that has not frozen its manifest yet is written (`Pending` /
/// [`TRIGGER_WAITING_FOR_POLICY_REASON`]); a frozen one is left as recorded
/// until the policy can run and its children are folded again.
pub(super) fn parked_trigger_status(
    policy: &SnapshotPolicy,
    now: DateTime<Utc>,
) -> Option<TriggerStatus> {
    let (_, recorded) = current_token(policy)?;
    if recorded.is_some_and(|r| !r.snapshots.is_empty()) {
        return None;
    }
    match trigger_plan(policy, false, &[], &[], now) {
        TriggerPlan::Wait { status } => Some(status),
        TriggerPlan::Idle
        | TriggerPlan::Mint { .. }
        | TriggerPlan::Track { .. }
        | TriggerPlan::Refused { .. } => None,
    }
}

/// **Pure.** The merge-patch body that turns the stored `status.trigger`
/// (`recorded`, ANY token) into `new`. `new` serialized alone is not enough:
/// its empty/absent fields are skipped, and a merge patch that does not name a
/// key leaves it standing — a new token would inherit the previous token's
/// `snapshots`, `reason` or per-child entries. So every key the stored value
/// has and `new` lacks is sent as `null`, one level into `children` too.
pub(super) fn trigger_status_patch(
    recorded: Option<&TriggerStatus>,
    new: &TriggerStatus,
) -> serde_json::Result<serde_json::Value> {
    let mut patch = serde_json::to_value(new)?;
    let Some(old) = recorded else {
        return Ok(patch);
    };
    let old = serde_json::to_value(old)?;
    if let (Some(old), Some(obj)) = (old.as_object(), patch.as_object_mut()) {
        for (key, old_value) in old {
            let Some(new_value) = obj.get_mut(key) else {
                obj.insert(key.clone(), serde_json::Value::Null);
                continue;
            };
            if key != "children" {
                continue;
            }
            let Some(new_map) = new_value.as_object_mut() else {
                continue;
            };
            for stale in old_value.as_object().into_iter().flat_map(|m| m.keys()) {
                new_map
                    .entry(stale.clone())
                    .or_insert(serde_json::Value::Null);
            }
        }
    }
    Ok(patch)
}
