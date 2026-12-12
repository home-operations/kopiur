//! The schedule's run outcome (#871): group this schedule's children by the slot
//! that fired them, find the newest slot whose children have ALL finished, and
//! fold it — monotonically — into `status.lastCompletedRun`,
//! `status.consecutiveFailures` and `status.lastSuccessfulSchedule`.
//!
//! Everything here is pure (no client, no clock), so the whole fold is
//! unit-tested in `tests/outcome.rs`. The reconcile computes the fold ONCE per
//! pass ([`super::reconcile::SchedulePass`]) and every status write carries it
//! ([`with_outcome`]), so the recorded outcome can never be overwritten by a
//! stale constant (the old fire paths hard-coded `consecutiveFailures: 0`).

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDateTime, Utc};
use kube::ResourceExt;

use kopiur_api::common::{RunVerdict, parse_rfc3339_utc};
use kopiur_api::consts::{SLOT_ANNOTATION, SLOT_SIZE_ANNOTATION};
use kopiur_api::snapshot_schedule::{
    MAX_RECORDED_FAILED_SNAPSHOTS, ScheduleRef, ScheduleRunOutcome, SnapshotScheduleStatus,
};
use kopiur_api::{Snapshot, SnapshotPhase};

use super::history::snapshot_terminal_time;
use crate::run_outcome::RunHealth;

/// The slot instant `child` was fired for: the [`SLOT_ANNOTATION`] stamp when
/// present and parseable, else the stamp encoded in the deterministic name of a
/// child created before the annotation existed — `<schedule>-<YYYYmmddHHMMSS>`,
/// the multi-policy `<schedule>-<policy>-<YYYYmmddHHMMSS>`, either optionally
/// followed by a `-…` fan-out suffix. `None` when neither yields a slot.
pub(super) fn slot_of(child: &Snapshot, schedule: &str) -> Option<DateTime<Utc>> {
    if let Some(at) = child
        .annotations()
        .get(SLOT_ANNOTATION)
        .and_then(|v| parse_rfc3339_utc(v))
    {
        return Some(at);
    }
    let rest = child
        .metadata
        .name
        .as_deref()?
        .strip_prefix(schedule)?
        .strip_prefix('-')?;
    // The multi-policy form embeds the child's policy name before the stamp;
    // strip it first, so a policy named e.g. `app-20240101000000` is never
    // read as the slot.
    let rest = child
        .spec
        .policy_ref
        .as_ref()
        .and_then(|p| rest.strip_prefix(p.name.as_str())?.strip_prefix('-'))
        .unwrap_or(rest);
    rest.split('-').find_map(parse_slot_stamp)
}

/// One name segment as a `YYYYmmddHHMMSS` slot stamp (UTC).
fn parse_slot_stamp(seg: &str) -> Option<DateTime<Utc>> {
    if seg.len() != 14 || !seg.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    NaiveDateTime::parse_from_str(seg, "%Y%m%d%H%M%S")
        .ok()
        .map(|n| n.and_utc())
}

/// A child's contribution to its slot's outcome.
enum ChildOutcome {
    Succeeded,
    Failed,
    /// Not finished (or not a run outcome this build can read): the slot is
    /// not complete while any child is here.
    Unfinished,
}

/// Exhaustive over [`SnapshotPhase`]: a new phase must say whether it ends a run.
fn child_outcome(child: &Snapshot) -> ChildOutcome {
    match child.status.as_ref().and_then(|s| s.phase.as_ref()) {
        None => ChildOutcome::Unfinished,
        Some(phase) => match phase {
            SnapshotPhase::Succeeded | SnapshotPhase::Unchanged => ChildOutcome::Succeeded,
            SnapshotPhase::Failed => ChildOutcome::Failed,
            SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unknown(_) => ChildOutcome::Unfinished,
        },
    }
}

/// A slot whose children have all finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CompletedSlot {
    /// The slot instant.
    pub at: DateTime<Utc>,
    /// When the last of its children finished (the latest terminal time; the
    /// slot instant when no child records one).
    pub completed_at: DateTime<Utc>,
    pub succeeded: u32,
    pub failed: u32,
    /// The failed children's names, sorted, at most
    /// [`MAX_RECORDED_FAILED_SNAPSHOTS`] (`failed` is the total).
    pub failed_snapshots: Vec<String>,
}

/// EVERY slot among `children` strictly newer than `after` (the recorded
/// `lastCompletedRun.at`; `None` = nothing recorded) whose children are ALL
/// terminal (`Succeeded` / `Unchanged` / `Failed`), **oldest first** — the
/// order [`fold_schedule_outcome`] folds them in, so several slots finishing
/// between two reconciles each count. A slot with any child still in flight —
/// or `Deleting`, or at a phase this build can't read — is skipped (a newer
/// complete slot is still returned). Children with no derivable slot are
/// ignored.
///
/// A slot at or before `after` is never returned, even one that finished only
/// now (`Allow`/`Replace` overlap): its outcome is **superseded** by the newer
/// one already recorded. Re-folding it would rewrite the streak out of order.
/// See [`schedule_folded_through`] for what that means for its Failed children.
pub(super) fn completed_slots_since(
    children: &[Snapshot],
    schedule: &str,
    after: Option<DateTime<Utc>>,
) -> Vec<CompletedSlot> {
    let mut slots: BTreeMap<DateTime<Utc>, Vec<&Snapshot>> = BTreeMap::new();
    for child in children {
        if let Some(at) = slot_of(child, schedule)
            && after.is_none_or(|a| at > a)
        {
            slots.entry(at).or_default().push(child);
        }
    }
    slots
        .into_iter()
        .filter_map(|(at, kids)| completed_slot(at, &kids))
        .collect()
}

/// The recorded `status.lastCompletedRun.at`, parsed — the `after` bound for
/// [`completed_slots_since`].
pub(super) fn recorded_run_at(status: Option<&SnapshotScheduleStatus>) -> Option<DateTime<Utc>> {
    status
        .and_then(|s| s.last_completed_run.as_ref())
        .and_then(|r| parse_rfc3339_utc(&r.at))
}

/// `Some` iff every child of the slot at `at` is terminal.
fn completed_slot(at: DateTime<Utc>, kids: &[&Snapshot]) -> Option<CompletedSlot> {
    let mut slot = CompletedSlot {
        at,
        completed_at: at,
        succeeded: 0,
        failed: 0,
        failed_snapshots: Vec::new(),
    };
    for kid in kids {
        match child_outcome(kid) {
            ChildOutcome::Unfinished => return None,
            ChildOutcome::Succeeded => slot.succeeded += 1,
            ChildOutcome::Failed => {
                slot.failed += 1;
                slot.failed_snapshots.push(kid.name_any());
            }
        }
        if let Some(t) = snapshot_terminal_time(kid) {
            slot.completed_at = slot.completed_at.max(t);
        }
    }
    // Children minted but gone before they finished (e.g. deleted by
    // `concurrencyPolicy: Replace`): the firing did not back everything up, so
    // they count as failed. Unnamed — they no longer exist — so they show up
    // only in `failed` (the message's "and N more").
    slot.failed = slot.failed.saturating_add(vanished_children(kids));
    slot.failed_snapshots.sort();
    slot.failed_snapshots
        .truncate(MAX_RECORDED_FAILED_SNAPSHOTS);
    Some(slot)
}

/// How many of a complete slot's minted children are missing: per policy (the
/// child's `spec.policyRef`), the [`SLOT_SIZE_ANNOTATION`] it was minted with
/// minus the children still present. A policy none of whose present children
/// carry the annotation (minted by an older operator) contributes nothing — it
/// is judged by the children present, as before.
fn vanished_children(kids: &[&Snapshot]) -> u32 {
    let mut per_policy: BTreeMap<&str, (u32, Option<u32>)> = BTreeMap::new();
    for kid in kids {
        let policy = kid
            .spec
            .policy_ref
            .as_ref()
            .map(|p| p.name.as_str())
            .unwrap_or_default();
        let size = kid
            .annotations()
            .get(SLOT_SIZE_ANNOTATION)
            .and_then(|v| v.parse::<u32>().ok());
        let entry = per_policy.entry(policy).or_insert((0, None));
        entry.0 += 1;
        entry.1 = entry.1.max(size);
    }
    per_policy
        .values()
        .map(|(present, size)| size.map_or(0, |n| n.saturating_sub(*present)))
        .sum()
}

/// The run-outcome fields this pass writes to status.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ScheduleOutcomeFold {
    pub last_completed_run: Option<ScheduleRunOutcome>,
    pub consecutive_failures: i64,
    pub last_successful_schedule: Option<ScheduleRef>,
    /// Whether this pass folded a NEW completed slot (the wait path's
    /// "must I write status?" input).
    pub changed: bool,
}

/// Fold `slots` into the recorded outcome, oldest first. **Monotonic:** only
/// a slot strictly newer than the recorded `lastCompletedRun.at` (and than the
/// slot folded before it) advances anything; with none, the recorded values
/// come back unchanged. Each failed slot extends the streak by one, each
/// successful one resets it to 0; `lastSuccessfulSchedule` is the newest
/// success and `lastCompletedRun` the newest slot folded.
pub(super) fn fold_schedule_outcome(
    status: Option<&SnapshotScheduleStatus>,
    mut slots: Vec<CompletedSlot>,
) -> ScheduleOutcomeFold {
    let mut fold = ScheduleOutcomeFold {
        last_completed_run: status.and_then(|s| s.last_completed_run.clone()),
        consecutive_failures: status
            .and_then(|s| s.consecutive_failures)
            .unwrap_or(0)
            .max(0),
        last_successful_schedule: status.and_then(|s| s.last_successful_schedule.clone()),
        changed: false,
    };
    let mut watermark = recorded_run_at(status);
    slots.sort_by_key(|s| s.at);
    // A recorded `lastCompletedRun.at` this build cannot parse gives no
    // watermark: replaying every visible slot would add each old failure to
    // the recorded streak again. Fold only the newest completed slot.
    if let Some(raw) = status
        .and_then(|s| s.last_completed_run.as_ref())
        .map(|r| r.at.as_str())
        .filter(|_| watermark.is_none())
    {
        tracing::warn!(
            recorded_at = raw,
            "SnapshotSchedule status.lastCompletedRun.at is not RFC3339, so only the newest \
             completed slot is folded (no replay of older slots); the next fold rewrites it"
        );
        let newest = slots.pop();
        slots = newest.into_iter().collect();
    }
    for slot in slots {
        if watermark.is_some_and(|w| slot.at <= w) {
            continue;
        }
        watermark = Some(slot.at);
        fold_one(&mut fold, slot);
    }
    fold
}

/// Advance `fold` by one completed slot newer than everything folded so far.
fn fold_one(fold: &mut ScheduleOutcomeFold, slot: CompletedSlot) {
    let at = slot.at.to_rfc3339();
    let verdict = if slot.failed > 0 {
        fold.consecutive_failures = fold.consecutive_failures.saturating_add(1);
        RunVerdict::Failed
    } else {
        fold.consecutive_failures = 0;
        fold.last_successful_schedule = Some(ScheduleRef {
            at: Some(at.clone()),
            ..Default::default()
        });
        RunVerdict::Succeeded
    };
    fold.last_completed_run = Some(ScheduleRunOutcome {
        at,
        completed_at: slot.completed_at.to_rfc3339(),
        verdict,
        succeeded: slot.succeeded,
        failed: slot.failed,
        failed_snapshots: slot.failed_snapshots,
    });
    fold.changed = true;
}

/// The fold as the shared readiness input ([`crate::run_outcome`]). The detail
/// names at most [`MAX_RECORDED_FAILED_SNAPSHOTS`] Snapshots plus "and N more".
pub(super) fn schedule_run_health(fold: &ScheduleOutcomeFold) -> RunHealth {
    let run = fold.last_completed_run.as_ref();
    RunHealth {
        verdict: run.map(|r| r.verdict.clone()),
        streak: u32::try_from(fold.consecutive_failures.max(0)).unwrap_or(u32::MAX),
        detail: run.map(run_detail).unwrap_or_default(),
    }
}

fn run_detail(run: &ScheduleRunOutcome) -> String {
    let named: Vec<&str> = run.failed_snapshots.iter().map(String::as_str).collect();
    let names = crate::run_outcome::cap_names(&named, run.failed as usize);
    format!(
        "{failed} of {total} Snapshot(s) of the {at} firing failed ({names})",
        failed = run.failed,
        total = run.failed.saturating_add(run.succeeded),
        at = run.at,
    )
}

/// Merge the fold's fields into a status merge-patch `body`. Every status
/// write carries them, so no path can clobber the recorded outcome with a stale
/// value. An empty `failedSnapshots` is written as an explicit `null` so a
/// merge patch clears the previous run's names.
pub(super) fn with_outcome(
    mut body: serde_json::Value,
    fold: &ScheduleOutcomeFold,
) -> serde_json::Value {
    let Some(obj) = body.as_object_mut() else {
        return body;
    };
    obj.insert(
        "consecutiveFailures".into(),
        serde_json::json!(fold.consecutive_failures),
    );
    if let Some(run) = &fold.last_completed_run {
        let mut v = serde_json::to_value(run).unwrap_or(serde_json::Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.entry("failedSnapshots")
                .or_insert(serde_json::Value::Null);
        }
        obj.insert("lastCompletedRun".into(), v);
    }
    if let Some(success) = &fold.last_successful_schedule {
        obj.insert(
            "lastSuccessfulSchedule".into(),
            serde_json::to_value(success).unwrap_or(serde_json::Value::Null),
        );
    }
    body
}

/// The fire paths' status body (minus conditions, generation and the outcome
/// fields [`with_outcome`] adds): the fired slot and the next pin.
pub(super) fn fired_status_body(
    slot: DateTime<Utc>,
    snapshot_ref: Option<String>,
    next_pin: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "lastSchedule": {
            "at": slot.to_rfc3339(),
            "snapshotRef": snapshot_ref.map(|n| serde_json::json!({ "name": n })),
        },
        "nextSchedule": next_pin,
    })
}

/// The failed-history prune guard: whether `child` is already folded into the
/// recorded `last` run — its terminal time is at or before
/// `lastCompletedRun.completedAt` AND (when derivable) its slot is at or before
/// `lastCompletedRun.at`. A Failed child not yet folded is kept, so pruning can
/// never erase a failure before it is counted. Nothing recorded ⇒ nothing is
/// folded.
///
/// **Superseded slots.** A slot that finishes only after a NEWER slot was
/// already folded is never folded itself ([`completed_slots_since`]): the newer
/// outcome supersedes it. Its Failed children are kept while they finished
/// after the recorded `completedAt`, and become prunable once a later fold's
/// `completedAt` passes their terminal time. That deliberately loses at most a
/// superseded, out-of-order outcome — never the latest one, which is always
/// recorded before any of its own children can be pruned.
pub(super) fn schedule_folded_through<'a>(
    last: Option<&ScheduleRunOutcome>,
    schedule: &'a str,
) -> impl Fn(&Snapshot) -> bool + 'a {
    let bound = last.and_then(|r| {
        Some((
            parse_rfc3339_utc(&r.at)?,
            parse_rfc3339_utc(&r.completed_at)?,
        ))
    });
    move |child| {
        bound.is_some_and(|(at, done)| {
            snapshot_terminal_time(child).is_some_and(|t| t <= done)
                && slot_of(child, schedule).is_none_or(|s| s <= at)
        })
    }
}
