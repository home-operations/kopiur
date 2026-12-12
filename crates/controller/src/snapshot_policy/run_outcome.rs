//! The policy's run outcome (#871): fold this policy's terminal, COUNTED
//! `Snapshot` children — per (repository x source) cell — into
//! `status.runOutcome.cells`, and reduce those cells to the shared
//! [`RunHealth`] that `LastRunSucceeded` (always) and, under
//! `readiness.mode: RunOutcome`, `Ready` are derived from.
//!
//! **Cells share the verification key space.** A cell's key is exactly the
//! `status.verificationStamps` key the same (repository, member) cell stamps
//! ([`crate::verification::stamp_key`]): `""` for the classic single-repo
//! single-source policy, the repository key for a multi-repo policy, `#<tag>`
//! for a `pvcSelector` member, `<repo>#<tag>` for both. One key space means one
//! liveness rule — a cell is current iff verification would consider its stamp
//! live — so the two surfaces cannot disagree about which cells exist.
//!
//! **Monotonic, per cell.** A cell only ever advances to runs strictly newer
//! than its recorded `(lastTerminalAt, snapshot)` pair, and EVERY such run is folded, oldest
//! first (the Task 3 schedule lesson): N failures between two reconciles extend
//! the streak by N, and a success resets it. A failed child pruned by retention
//! therefore never heals its cell — the recorded failure stands until a newer
//! run in that cell succeeds. The prune guard
//! ([`super::prune_guard::policy_cells_folded_through`]) keeps a counted Failed child until its cell has
//! recorded it (or nothing ever can).
//!
//! Everything here is pure except [`resolve_cell_members`], so the fold's
//! truth table is unit-tested in `tests/run_outcome.rs`.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use kube::ResourceExt;

use kopiur_api::common::{CountedRuns, RepositoryRef, RunVerdict, parse_rfc3339_utc};
use kopiur_api::consts::TRIGGER_TOKEN_ANNOTATION;
use kopiur_api::snapshot_policy::{CellOutcome, PolicyRunOutcome};
use kopiur_api::snapshot_schedule::MAX_RECORDED_FAILED_SNAPSHOTS;
use kopiur_api::{Origin, Snapshot, SnapshotPhase, SnapshotPolicy};

use super::verify_schedule::child_kopia_source_path;
use crate::context::Context;
use crate::error::Result;
use crate::run_outcome::{RunHealth, TriggerGate};
use crate::snapshot_schedule::snapshot_terminal_time;
use crate::verification::{VerifyMember, member_tag, stamp_key};

/// The (repository x source) cell `s` belongs to under `policy`, in the
/// verification stamp-key space: the repository segment only for a multi-repo
/// policy (from the child's mint-time `spec.repository` pin), the member
/// segment only for a `pvcSelector` policy (the [`member_tag`] of the kopia
/// source path the child backed up). `""` for a single-repo single-source
/// policy.
///
/// A child whose segment cannot be derived (a multi-repo child with no pin, a
/// selector child whose source no longer resolves) gets a key no current cell
/// has, so it is never folded into a live cell it may not belong to.
pub(crate) fn cell_key_of(policy: &SnapshotPolicy, s: &Snapshot) -> String {
    derive_cell_key(policy, s).unwrap_or_else(|| UNDERIVABLE_CELL_KEY.to_string())
}

/// The key of a child whose cell segment cannot be derived. `#` parses to an
/// empty repository AND an empty member tag, a pair no current cell has (a
/// member tag is 12 hex chars), so such a child is never folded into — nor
/// held for — a live cell.
pub(super) const UNDERIVABLE_CELL_KEY: &str = "#";

fn derive_cell_key(policy: &SnapshotPolicy, s: &Snapshot) -> Option<String> {
    let repo = match kopiur_api::is_multi_repo(&policy.spec) {
        true => Some(kopiur_api::common::repo_key(
            s.spec.repository.as_ref()?,
            s.namespace().as_deref().unwrap_or_default(),
        )),
        false => None,
    };
    let member = match policy.spec.sources.iter().any(|x| x.pvc_selector.is_some()) {
        true => Some(member_tag(&child_kopia_source_path(policy, s)?)),
        false => None,
    };
    Some(stamp_key(repo.as_deref(), member.as_deref()).unwrap_or_default())
}

/// Whether `s` counts toward the policy's verdict under `counted`. Exhaustive
/// over [`Origin`]: scheduled runs always count; a manual run counts under
/// `All`, and under `ScheduledAndTriggered` only when a `spec.trigger.manual`
/// token minted it ([`TRIGGER_TOKEN_ANNOTATION`]); catalog rows (discovered,
/// adopted, replicated) and an origin this build can't read never do. A
/// terminating child never counts — it is on its way out.
pub(super) fn counts(s: &Snapshot, counted: CountedRuns) -> bool {
    if s.metadata.deletion_timestamp.is_some() {
        return false;
    }
    match crate::snapshot::resolve_origin(s) {
        Some(Origin::Scheduled) => true,
        Some(Origin::Manual) => match counted {
            CountedRuns::All => true,
            CountedRuns::ScheduledAndTriggered => {
                s.annotations().contains_key(TRIGGER_TOKEN_ANNOTATION)
            }
        },
        Some(Origin::Discovered | Origin::Adopted | Origin::Replicated) | None => false,
    }
}

/// How one finished child turned out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Finished {
    Succeeded,
    Failed,
}

/// Exhaustive over [`SnapshotPhase`]: a new phase must say whether it ends a
/// run. `Unchanged` (nothing to upload) is a success.
pub(super) fn finished(s: &Snapshot) -> Option<Finished> {
    match s.status.as_ref().and_then(|st| st.phase.as_ref())? {
        SnapshotPhase::Succeeded | SnapshotPhase::Unchanged => Some(Finished::Succeeded),
        SnapshotPhase::Failed => Some(Finished::Failed),
        SnapshotPhase::Pending
        | SnapshotPhase::Running
        | SnapshotPhase::Deleting
        | SnapshotPhase::Discovered
        | SnapshotPhase::Unknown(_) => None,
    }
}

/// Fold `children` into the recorded `prev` cells.
///
/// For each LIVE key, every counted terminal child whose `(terminal time,
/// name)` is strictly after the cell's recorded `(lastTerminalAt, snapshot)`
/// is folded, oldest first. The watermark is that PAIR, not the time alone:
/// two runs finishing in the same second must both fold (a time-only
/// watermark folded the first by name and silently dropped the second —
/// a `Failed` sibling could vanish behind a `Succeeded` one). `Failed` extends the cell's streak by one, a success resets it to 0,
/// and the cell's verdict / `lastTerminalAt` / `snapshot` become the newest
/// folded child's. With nothing newer, the recorded cell is kept verbatim —
/// a pruned failure never heals. Cells whose key is not in `live_keys` are
/// dropped. Returns the cells sorted by key and whether they differ from
/// `prev`.
pub(super) fn fold_cells(
    policy: &SnapshotPolicy,
    prev: &[CellOutcome],
    children: &[Snapshot],
    counted: CountedRuns,
    live_keys: &BTreeSet<String>,
) -> (Vec<CellOutcome>, bool) {
    let mut cells: BTreeMap<String, CellOutcome> = prev
        .iter()
        .filter(|c| live_keys.contains(&c.key))
        .map(|c| (c.key.clone(), c.clone()))
        .collect();
    let mut runs: BTreeMap<String, Vec<(DateTime<Utc>, String, Finished)>> = BTreeMap::new();
    for child in children.iter().filter(|c| counts(c, counted)) {
        let (Some(outcome), Some(t)) = (finished(child), snapshot_terminal_time(child)) else {
            continue;
        };
        let key = cell_key_of(policy, child);
        if live_keys.contains(&key) {
            runs.entry(key)
                .or_default()
                .push((t, child.name_any(), outcome));
        }
    }
    for (key, mut rows) in runs {
        rows.sort();
        let mut watermark = cells.get(&key).and_then(cell_watermark);
        for (t, name, outcome) in rows {
            if watermark
                .as_ref()
                .is_some_and(|(wt, wn)| (t, name.as_str()) <= (*wt, wn.as_str()))
            {
                continue;
            }
            watermark = Some((t, name.clone()));
            let streak = cells.get(&key).map_or(0, |c| c.consecutive_failures);
            let (verdict, consecutive_failures) = match outcome {
                Finished::Failed => (RunVerdict::Failed, streak.saturating_add(1)),
                Finished::Succeeded => (RunVerdict::Succeeded, 0),
            };
            cells.insert(
                key.clone(),
                CellOutcome {
                    key: key.clone(),
                    last_terminal_at: t.to_rfc3339(),
                    verdict,
                    consecutive_failures,
                    snapshot: name,
                },
            );
        }
    }
    let cells: Vec<CellOutcome> = cells.into_values().collect();
    let changed = cells.as_slice() != prev;
    (cells, changed)
}

/// A recorded cell's fold watermark: its `(lastTerminalAt, snapshot)` pair.
pub(super) fn cell_watermark(c: &CellOutcome) -> Option<(DateTime<Utc>, String)> {
    Some((parse_rfc3339_utc(&c.last_terminal_at)?, c.snapshot.clone()))
}

/// Reduce the cells to the shared readiness input: `Failed` when any cell's
/// latest run failed (streak = the longest failing streak — the threshold is
/// per cell), else `Unknown` when any cell carries a verdict this build can't
/// read, else `Succeeded`; `None` before any cell has a run. The detail names
/// the failing cells' Snapshots, at most [`MAX_RECORDED_FAILED_SNAPSHOTS`] plus
/// "and N more".
pub(super) fn policy_run_health(cells: &[CellOutcome]) -> RunHealth {
    let mut failing: Vec<&CellOutcome> = Vec::new();
    let mut unknown: Option<&str> = None;
    for cell in cells {
        match &cell.verdict {
            RunVerdict::Failed => failing.push(cell),
            RunVerdict::Unknown(raw) => unknown = unknown.or(Some(raw.as_str())),
            RunVerdict::Succeeded => {}
        }
    }
    if !failing.is_empty() {
        let streak = failing
            .iter()
            .map(|c| c.consecutive_failures.max(1))
            .max()
            .unwrap_or(1);
        return RunHealth {
            verdict: Some(RunVerdict::Failed),
            streak,
            detail: failing_detail(&failing, cells.len()),
        };
    }
    let verdict = match (cells.is_empty(), unknown) {
        (true, _) => None,
        (false, Some(raw)) => Some(RunVerdict::Unknown(raw.to_string())),
        (false, None) => Some(RunVerdict::Succeeded),
    };
    RunHealth {
        verdict,
        streak: 0,
        detail: String::new(),
    }
}

fn failing_detail(failing: &[&CellOutcome], total: usize) -> String {
    let mut names: Vec<&str> = failing.iter().map(|c| c.snapshot.as_str()).collect();
    names.sort_unstable();
    let more = names.len().saturating_sub(MAX_RECORDED_FAILED_SNAPSHOTS);
    names.truncate(MAX_RECORDED_FAILED_SNAPSHOTS);
    let mut listed = names.join(", ");
    if more > 0 {
        listed.push_str(&format!(", and {more} more"));
    }
    format!(
        "{failed} of {total} (repository x source) cell(s) failed their latest run \
         (Snapshot {listed})",
        failed = failing.len(),
    )
}

/// The current cells, in the verification key space: every (repository x
/// member) pair of `repo_targets` x `members`. `None` when this pass cannot
/// tell — the members could not be resolved, or a `pvcSelector` matched
/// nothing (the verification fold's `Undecided`): the caller then prunes no
/// cell, because deleting a live cell's recorded failure on a one-reconcile
/// selector blip would heal it silently.
pub(super) fn live_cell_keys(
    policy: &SnapshotPolicy,
    repo_targets: &[&RepositoryRef],
    members: Option<&[VerifyMember]>,
    namespace: &str,
) -> Option<BTreeSet<String>> {
    let members = members.filter(|m| !m.is_empty())?;
    let repos: Vec<Option<String>> = match kopiur_api::is_multi_repo(&policy.spec) {
        true => repo_targets
            .iter()
            .map(|r| Some(kopiur_api::common::repo_key(r, namespace)))
            .collect(),
        false => vec![None],
    };
    Some(
        repos
            .iter()
            .flat_map(|r| {
                members.iter().map(move |m| {
                    stamp_key(r.as_deref(), m.member_tag.as_deref()).unwrap_or_default()
                })
            })
            .collect(),
    )
}

/// This pass's run-outcome fold: the cells and `foldedAt` to write, and the
/// readiness input.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PolicyRunFold {
    pub(super) cells: Vec<CellOutcome>,
    pub(super) folded_at: Option<String>,
    pub(super) health: RunHealth,
}

/// [`fold_cells`] + [`policy_run_health`] over the policy's recorded status,
/// plus the `foldedAt` stamp.
///
/// `live = None` (undecided this pass) keeps every recorded cell, folds any
/// child into its own cell — except the underivable [`UNDERIVABLE_CELL_KEY`],
/// which never becomes a cell — and leaves `foldedAt` untouched.
///
/// On a DECIDED pass `foldedAt` advances to `max(now, newest visible terminal
/// time)` — but only when some visible terminal child finished after the
/// recorded value (or none is recorded yet). Otherwise it keeps the recorded
/// value, so a steady-state pass writes nothing. The `max` keeps a child whose
/// `endTime` is ahead of this controller's clock from re-stamping every pass.
pub(super) fn fold_policy_runs(
    policy: &SnapshotPolicy,
    children: &[Snapshot],
    live: Option<&BTreeSet<String>>,
    now: DateTime<Utc>,
) -> PolicyRunFold {
    let counted =
        kopiur_api::common::effective_policy_readiness(policy.spec.readiness.as_ref()).counted_runs;
    let prev = recorded_cells(policy);
    let recorded_folded_at = recorded_run_outcome(policy).and_then(|r| r.folded_at.clone());
    let keep_all: BTreeSet<String>;
    let (live, folded_at) = match live {
        Some(l) => (l, advance_folded_at(recorded_folded_at, children, now)),
        None => {
            keep_all = prev
                .iter()
                .map(|c| c.key.clone())
                .chain(children.iter().map(|c| cell_key_of(policy, c)))
                .filter(|k| k != UNDERIVABLE_CELL_KEY)
                .collect();
            (&keep_all, recorded_folded_at)
        }
    };
    let (cells, _) = fold_cells(policy, prev, children, counted, live);
    let health = policy_run_health(&cells);
    PolicyRunFold {
        cells,
        folded_at,
        health,
    }
}

/// See [`fold_policy_runs`]: the decided pass's `foldedAt`.
fn advance_folded_at(
    recorded: Option<String>,
    children: &[Snapshot],
    now: DateTime<Utc>,
) -> Option<String> {
    let newest = children
        .iter()
        .filter(|c| finished(c).is_some())
        .filter_map(snapshot_terminal_time)
        .max();
    let Some(newest) = newest else {
        return recorded;
    };
    let prior = recorded.as_deref().and_then(parse_rfc3339_utc);
    match prior {
        Some(p) if newest <= p => recorded,
        Some(_) | None => Some(now.max(newest).to_rfc3339()),
    }
}

/// The recorded (pre-fold) `status.runOutcome`.
pub(super) fn recorded_run_outcome(policy: &SnapshotPolicy) -> Option<&PolicyRunOutcome> {
    policy.status.as_ref().and_then(|s| s.run_outcome.as_ref())
}

/// The cells recorded in `status.runOutcome` (pre-fold).
pub(super) fn recorded_cells(policy: &SnapshotPolicy) -> &[CellOutcome] {
    recorded_run_outcome(policy)
        .map(|r| r.cells.as_slice())
        .unwrap_or_default()
}

/// The `spec.trigger.manual` gate for this pass — the ONE place the policy's
/// trigger state enters the readiness fold. `status` is the `status.trigger`
/// this pass writes (the trigger plan's), or `None` to read the recorded one;
/// see [`super::trigger_gate::trigger_gate`].
pub(super) fn policy_trigger_gate(
    policy: &SnapshotPolicy,
    status: Option<&kopiur_api::snapshot_policy::TriggerStatus>,
    children: &[Snapshot],
) -> TriggerGate {
    let recorded = policy.status.as_ref().and_then(|s| s.trigger.as_ref());
    super::trigger_gate::trigger_gate(policy.spec.trigger.as_ref(), status.or(recorded), children)
}

/// The policy's (repository x member) members for this pass — the same
/// resolution verification uses ([`crate::verification::resolve_verify_members`];
/// no apiserver call unless a source is a `pvcSelector`). An error is fatal
/// only when `spec.verification` needs the members (as before); otherwise it
/// is logged and the run-outcome fold treats the cells as undecided (`None`).
pub(super) async fn resolve_cell_members(
    ctx: &Context,
    config: &SnapshotPolicy,
    name: &str,
) -> Result<Option<Vec<VerifyMember>>> {
    match crate::verification::resolve_verify_members(ctx, config).await {
        Ok(members) => Ok(Some(members)),
        Err(e) if config.spec.verification.is_some() => Err(e),
        Err(e) => {
            tracing::warn!(
                policy = %name,
                error = %e,
                "could not resolve the policy's pvcSelector members, so this pass prunes no \
                 run-outcome cell. It retries on the next reconcile."
            );
            Ok(None)
        }
    }
}
