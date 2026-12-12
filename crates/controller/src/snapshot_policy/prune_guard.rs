//! The policy half of the failed-history prune guard (#871): when pruning a
//! `Failed` child can no longer erase a failure the policy's per-cell fold
//! ([`super::run_outcome`]) has yet to count — and the defence cap that keeps
//! failure history bounded even when that fold stalls.

use kube::ResourceExt;

use kopiur_api::common::{CountedRuns, parse_rfc3339_utc};
use kopiur_api::{Snapshot, SnapshotPolicy};

use super::run_outcome::{
    Finished, UNDERIVABLE_CELL_KEY, cell_key_of, cell_watermark, counts, finished, recorded_cells,
    recorded_run_outcome,
};
use crate::snapshot_schedule::snapshot_terminal_time;

/// The policy half of the failed-history prune guard: whether pruning the
/// `Failed` `child` can no longer erase a failure the policy's cells have yet
/// to count. Read from the RECORDED (pre-fold) `status.runOutcome`. Used by
/// BOTH the policy's failed-manual bound and (AND-ed with the schedule's own
/// guard) the schedule's failed-history bound. True iff ANY of:
///
/// - the child does not count under `countedRuns`, or has no terminal time —
///   no fold will ever record it;
/// - (i) its cell is the underivable [`UNDERIVABLE_CELL_KEY`] — likewise;
/// - (ii) its cell is recorded through it: the cell's `(lastTerminalAt,
///   snapshot)` is at or after the child's `(terminal time, name)` (the same
///   pair watermark [`fold_cells`] advances on);
/// - (iii) a DECIDED fold ran after it finished (`foldedAt` ≥ its terminal
///   time) and its cell is not recorded — the cell is gone, nothing to protect;
/// - (iv) the defence cap: at least `max(limit, 1)` NEWER counted `Failed`
///   siblings in the same cell are in `population` ([`cell_cap_reached`]) —
///   floored at 1 so the cap NEVER releases a cell's newest failure, even under
///   `failedJobsHistoryLimit: 0` (that one waits for (i)-(iii) instead). Rows per cell
///   stay bounded even if the policy's fold stalls (its reconcile keeps exiting
///   before the status write), and the cell cannot lose its `Failed` verdict
///   because newer failures remain. The one cost: while the fold is stalled, a
///   `failureThreshold` above `failedJobsHistoryLimit` can later read a streak
///   floored at the rows that survived.
///
/// `policy = None` (unreadable this pass) fails CLOSED except for (iv), which
/// needs only the children (see [`cell_cap_reached`]).
///
/// Accepted narrow race in (iii): `foldedAt` is a wall-clock stamp, so a new
/// cell's first failure that had ALREADY finished but was not yet visible in
/// the cache to the decided pass that stamped it can be pruned unrecorded.
/// It needs the cache to lag a whole fold pass behind; it is not mitigated.
pub(crate) fn policy_cells_folded_through<'a>(
    policy: Option<&'a SnapshotPolicy>,
    population: &'a [Snapshot],
    limit: u32,
) -> impl Fn(&Snapshot) -> bool + 'a {
    move |child| {
        if cell_cap_reached(policy, population, limit, child) {
            return true;
        }
        let Some(policy) = policy else {
            return false;
        };
        let counted =
            kopiur_api::common::effective_policy_readiness(policy.spec.readiness.as_ref())
                .counted_runs;
        if !counts(child, counted) {
            return true;
        }
        let Some(t) = snapshot_terminal_time(child) else {
            return true;
        };
        let key = cell_key_of(policy, child);
        if key == UNDERIVABLE_CELL_KEY {
            return true;
        }
        let name = child.name_any();
        match recorded_cells(policy).iter().find(|c| c.key == key) {
            Some(cell) => {
                cell_watermark(cell).is_some_and(|(wt, wn)| (wt, wn.as_str()) >= (t, name.as_str()))
            }
            None => recorded_run_outcome(policy)
                .and_then(|r| r.folded_at.as_deref())
                .and_then(parse_rfc3339_utc)
                .is_some_and(|at| at >= t),
        }
    }
}

/// The (iv) defence cap of [`policy_cells_folded_through`]: whether at least
/// `max(limit, 1)` counted, non-terminating `Failed` rows of `child`'s cell (same
/// `policyRef`) finished strictly after it, by `(terminal time, name)`.
///
/// With the policy readable the cell and the counting are the policy's own.
/// Without it, the cell is approximated by `(spec.repository pin,
/// spec.source target)` and every scheduled or manual run counts — a
/// partition at least as fine as the real one (the real cell is a function of
/// those two fields), so the approximation can only find FEWER siblings and
/// keep more, never prune more.
fn cell_cap_reached(
    policy: Option<&SnapshotPolicy>,
    population: &[Snapshot],
    limit: u32,
    child: &Snapshot,
) -> bool {
    let Some(t) = snapshot_terminal_time(child) else {
        return false;
    };
    let counted = policy.map_or(CountedRuns::All, |p| {
        kopiur_api::common::effective_policy_readiness(p.spec.readiness.as_ref()).counted_runs
    });
    let key = |s: &Snapshot| match policy {
        Some(p) => cell_key_of(p, s),
        None => proxy_cell_key(s),
    };
    let mine = (t, child.name_any());
    let my_key = key(child);
    let newer = population
        .iter()
        .filter(|s| s.spec.policy_ref == child.spec.policy_ref)
        .filter(|s| finished(s) == Some(Finished::Failed) && counts(s, counted))
        .filter(|s| snapshot_terminal_time(s).is_some_and(|st| (st, s.name_any()) > mine))
        .filter(|s| key(s) == my_key)
        .count();
    // Floored at 1: `failedJobsHistoryLimit: 0` ("keep none") must not make
    // the cap vacuously true and release an unrecorded newest failure.
    newer >= (limit as usize).max(1)
}

/// The policy-free cell approximation for [`cell_cap_reached`].
fn proxy_cell_key(s: &Snapshot) -> String {
    let ns = s.namespace().unwrap_or_default();
    let repo = s
        .spec
        .repository
        .as_ref()
        .map(|r| kopiur_api::common::repo_key(r, &ns))
        .unwrap_or_default();
    let source = s
        .spec
        .source
        .as_ref()
        .map(|src| match &src.target {
            kopiur_api::snapshot::SnapshotSourceTarget::Pvc(p) => {
                format!("{}/{}/{}", src.source_index, p.namespace, p.name)
            }
        })
        .unwrap_or_default();
    format!("{repo}|{source}")
}
