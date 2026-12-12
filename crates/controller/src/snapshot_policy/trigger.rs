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
//! across reconciles and replicas, and a manifest child that vanished while
//! the token is still running is simply applied again.
//!
//! **Terminal is pinned.** Once `Succeeded` or `Failed`, a token's phase never
//! changes: the plan is [`TriggerPlan::Idle`] for it, so retention pruning its
//! children later cannot rewrite history. A new token re-arms.

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::ResourceExt;
use sha2::{Digest, Sha256};

use kopiur_api::common::PolicyRef;
use kopiur_api::consts::{
    FANOUT_TOO_LARGE_REASON, NO_SOURCES_MATCHED_REASON, TRIGGER_TOKEN_ANNOTATION,
    TRIGGER_WAITING_FOR_IN_FLIGHT_REASON, TRIGGER_WAITING_FOR_POLICY_REASON,
    TRIGGERED_RUN_FAILED_REASON,
};
use kopiur_api::expand::{ExpandedMember, MintCell, fanout_child_name_for, mint_cells};
use kopiur_api::snapshot::{SnapshotSourceTarget, SnapshotSpec};
use kopiur_api::snapshot_policy::{TriggerConcurrency, TriggerPhase, TriggerStatus};
use kopiur_api::{Origin, Snapshot, SnapshotPhase, SnapshotPolicy};

use super::run_outcome::{Finished, cell_key_of, finished};
use crate::consts::{CONFIG_LABEL, ORIGIN_LABEL};
use crate::snapshot_schedule::fanout_cap_exceeded;

/// The full lowercase hex SHA-256 of `token` — the value of
/// [`TRIGGER_TOKEN_ANNOTATION`] on every child the token mints.
pub(crate) fn trigger_hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The marker between the policy name and the token hash in a child name.
const TRIGGER_MARKER: &str = "-trigger-";
/// The DNS-subdomain bound on an object name.
const MAX_OBJECT_NAME: usize = 253;

/// The per-token base name, `<policy>-trigger-<sha256(token)[..8]>` — the
/// trigger's counterpart of the schedule's `<schedule>-<slot>`. The policy
/// segment is clipped so the base stays a valid object name for any policy
/// name; the hash segment never is.
pub(super) fn trigger_base_name(policy: &SnapshotPolicy, token: &str) -> String {
    let hash = trigger_hash(token);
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
/// child LIST and the run-outcome fold see it), the token's
/// [`TRIGGER_TOKEN_ANNOTATION`] (so `countedRuns: ScheduledAndTriggered` counts
/// it), the policy's `defaultDeletionPolicy` (stamped before admission, or the
/// webhook would apply its origin default), and — when given — the policy as
/// controller owner. No `onScheduleDelete`: no schedule owns it.
pub(super) fn trigger_child(
    policy: &SnapshotPolicy,
    token: &str,
    cell: &MintCell,
    owner: Option<OwnerReference>,
) -> Snapshot {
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
        owner,
    );
    child.metadata.annotations = Some(std::collections::BTreeMap::from([(
        TRIGGER_TOKEN_ANNOTATION.to_string(),
        trigger_hash(token),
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
///   to re-apply a missing manifest child.
/// * `children`: every child of the policy (the CONFIG_LABEL LIST).
///
/// A fresh token with zero cells waits `Pending` / [`NO_SOURCES_MATCHED_REASON`]
/// (whether that holds `Ready` is `onNoSources`, decided by the gate). Over the
/// fan-out cap it is [`TriggerPlan::Refused`]. Otherwise the manifest is frozen
/// and each manifest child is folded: present ⇒ its phase counts (`Succeeded`
/// and `Unchanged` succeed); missing ⇒ re-applied, unless `concurrency: Wait`
/// and another run of that cell is in flight, or the policy cannot run (then it
/// waits); missing with no current cell (its source is gone) ⇒ it can never
/// finish, so it counts as failed. All finished ⇒ `Succeeded`, or `Failed` if
/// any failed.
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
    let mut status = recorded.cloned().unwrap_or_else(|| TriggerStatus {
        manual: Some(token.to_string()),
        requested_at: Some(now.to_rfc3339()),
        ..TriggerStatus::default()
    });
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
        token,
        &status.snapshots,
        policy_runnable,
        cells,
        children,
    );
    fold.into_plan(status, now)
}

fn pending(mut status: TriggerStatus, reason: &str) -> TriggerStatus {
    status.phase = Some(TriggerPhase::Pending);
    status.reason = Some(reason.to_string());
    status
}

/// Where each manifest child of the token stands this pass.
#[derive(Default)]
struct ManifestFold {
    /// Some manifest child exists (or is applied this pass).
    started: bool,
    /// Some existing child has not finished.
    running: bool,
    /// Children finished `Failed`, or lost for good.
    failed: usize,
    /// Missing children to apply now.
    to_mint: Vec<MintCell>,
    /// Missing children held by an in-flight run of their cell.
    busy: bool,
    /// Missing children held because the policy cannot run.
    parked: bool,
}

fn fold_manifest(
    policy: &SnapshotPolicy,
    token: &str,
    manifest: &[String],
    runnable: bool,
    cells: &[MintCell],
    children: &[Snapshot],
) -> ManifestFold {
    let hash = trigger_hash(token);
    let mut fold = ManifestFold::default();
    for name in manifest {
        match children.iter().find(|c| c.name_any() == *name) {
            // Another token's child under this name (an 8-hex prefix
            // collision): this token's child can never be created here.
            Some(c) if c.annotations().get(TRIGGER_TOKEN_ANNOTATION) != Some(&hash) => {
                fold.failed += 1;
            }
            Some(c) => {
                fold.started = true;
                match finished(c) {
                    Some(Finished::Succeeded) => {}
                    Some(Finished::Failed) => fold.failed += 1,
                    None => fold.running = true,
                }
            }
            None if !runnable => fold.parked = true,
            None => match cells.iter().find(|c| c.name == *name) {
                None => fold.failed += 1,
                Some(cell) => {
                    let wait = match policy.spec.trigger.as_ref().map(|t| t.concurrency) {
                        Some(TriggerConcurrency::Allow) => false,
                        Some(TriggerConcurrency::Wait) | None => {
                            cell_in_flight(policy, token, cell, manifest, children)
                        }
                    };
                    match wait {
                        true => fold.busy = true,
                        false => fold.to_mint.push(cell.clone()),
                    }
                }
            },
        }
    }
    fold
}

impl ManifestFold {
    fn into_plan(self, mut status: TriggerStatus, now: DateTime<Utc>) -> TriggerPlan {
        let minting = !self.to_mint.is_empty();
        if self.running || minting || self.busy || self.parked {
            status.phase = Some(match self.started || minting {
                true => TriggerPhase::Running,
                false => TriggerPhase::Pending,
            });
            status.reason = match (self.busy, self.parked) {
                (true, _) => Some(TRIGGER_WAITING_FOR_IN_FLIGHT_REASON.to_string()),
                (false, true) => Some(TRIGGER_WAITING_FOR_POLICY_REASON.to_string()),
                (false, false) => None,
            };
            return match (minting, self.started) {
                (true, _) => TriggerPlan::Mint {
                    cells: self.to_mint,
                    status,
                },
                (false, true) => TriggerPlan::Track { status },
                (false, false) => TriggerPlan::Wait { status },
            };
        }
        let (phase, reason) = if self.failed == 0 {
            (TriggerPhase::Succeeded, None)
        } else {
            (
                TriggerPhase::Failed,
                Some(TRIGGERED_RUN_FAILED_REASON.to_string()),
            )
        };
        status.phase = Some(phase);
        status.reason = reason;
        status.completed_at = Some(now.to_rfc3339());
        TriggerPlan::Track { status }
    }
}

/// Whether a run of `cell` other than this token's own manifest children is
/// in flight — what `concurrency: Wait` waits for. Any scheduled or manual run
/// of the same (repository x source) cell counts, including an EARLIER token's
/// child (never cancelled); catalog rows (discovered, adopted, replicated)
/// never run a mover and never hold it.
fn cell_in_flight(
    policy: &SnapshotPolicy,
    token: &str,
    cell: &MintCell,
    manifest: &[String],
    children: &[Snapshot],
) -> bool {
    let key = cell_key_of(policy, &trigger_child(policy, token, cell, None));
    children
        .iter()
        .filter(|c| !manifest.contains(&c.name_any()))
        .filter(|c| run_in_flight(c))
        .any(|c| cell_key_of(policy, c) == key)
}

/// Whether `s` is a backup run still going. Exhaustive over [`Origin`] and
/// [`SnapshotPhase`]: a not-yet-observed child (no phase) is in flight; a
/// terminating one, a finished one, or a phase this build can't read is not
/// (never wedge a trigger on a value we can't interpret).
fn run_in_flight(s: &Snapshot) -> bool {
    if s.metadata.deletion_timestamp.is_some() {
        return false;
    }
    match crate::snapshot::resolve_origin(s) {
        Some(Origin::Scheduled | Origin::Manual) => {}
        Some(Origin::Discovered | Origin::Adopted | Origin::Replicated) | None => return false,
    }
    match s.status.as_ref().and_then(|st| st.phase.as_ref()) {
        None | Some(SnapshotPhase::Pending | SnapshotPhase::Running) => true,
        Some(
            SnapshotPhase::Succeeded
            | SnapshotPhase::Unchanged
            | SnapshotPhase::Failed
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unknown(_),
        ) => false,
    }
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
