//! The `SnapshotPolicy` reconciler — the *recipe* (ADR §4.4).
//!
//! Responsibilities:
//! 1. Defensive re-validation via `api::validate`.
//! 2. Resolve identity via `api::identity` and pin it to `status.resolved`.
//! 3. Enforce GFS retention by calling `api::retention::select_kept` over the
//!    matching `Snapshot` CRs and deleting those outside the kept set (deletion
//!    goes through the `Snapshot` finalizer path, never a raw snapshot delete).
//!
//! The retention selection is reused verbatim from `api::retention` — this
//! module only adapts `Snapshot` CRs to its `SnapshotLike` trait and decides which
//! CRs to delete, both of which are pure and unit-tested here.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use kube::api::{DeleteParams, ListParams, PostParams};
use kube::runtime::controller::Action;
use kube::{Api, ResourceExt};

use kopiur_api::common::{PolicyDeletePolicy, RepositoryRef, Retention};
use kopiur_api::retention::select_kept;
use kopiur_api::snapshot::PrunedBy;
use kopiur_api::{Origin, Snapshot, SnapshotPolicy, validate};

use crate::consts::{CONFIG_LABEL, POLICY_CLEANUP_FINALIZER};
use crate::context::Context;
use crate::error::{Error, Result, error_policy_for};
use crate::io;
use crate::metrics::PolicyCascadeMode;

/// The retention population and its bucketing live in
/// [`kopiur_api::retention`], where the web UI's "would retention keep this?"
/// preview can reach them: a preview built from a different population, or
/// bucketed differently, answers about a set this reconciler will never
/// evaluate. Re-exported under the names this module has always used so its
/// call sites and its behaviour are unchanged.
pub use kopiur_api::retention::{SnapshotRetentionView, retention_group_key, retention_view};

/// Decide which `Snapshot` CR names to delete under a GFS `policy`. Wraps
/// `api::retention::select_kept`; returns the `delete` set. Snapshots that are not
/// terminal-successful are ignored entirely (never selected for deletion here).
/// `policy_is_multi` is [`kopiur_api::is_multi_repo`] over the CURRENT spec —
/// see [`retention_group_key`] for how it shapes the buckets.
pub fn backups_to_delete(
    backups: &[Snapshot],
    policy: &Retention,
    policy_is_multi: bool,
) -> Vec<String> {
    // GFS is applied PER SOURCE, not per policy. `select_kept` has no grouping
    // key, so feeding one policy's whole child set through it once would make a
    // 7-PVC `pvcSelector` fan-out under `keepDaily: 7` keep SEVEN SNAPSHOTS
    // TOTAL — one day across all seven volumes — instead of seven days each.
    // That is silent data loss introduced by the fan-out, so the grouping is
    // not optional (#346).
    //
    // Un-fanned Snapshots all share the empty key, so a single-source policy is
    // exactly one bucket and behaves byte-for-byte as before.
    //
    // The population and the bucketing (including the #382 C1 exclusion of
    // terminating rows) are `kopiur_api::retention::retention_buckets`, shared
    // with the web UI's retention preview so the two cannot evaluate different
    // sets. Only the "which side of the line" decision is here.
    let refs: Vec<&Snapshot> = backups.iter().collect();
    kopiur_api::retention::retention_buckets(&refs, policy_is_multi)
        .values()
        .flat_map(|views| select_kept(views, policy).delete)
        .collect()
}

/// **Pure.** The `Unchanged` Snapshots to prune: everything past the newest
/// `limit`, newest first.
///
/// These rows are bounded by NOTHING else. GFS retention skips them —
/// [`retention_view`] requires `Succeeded` *and* a recorded `status.snapshot`,
/// and an `Unchanged` run has neither, which is correct: a restore point that
/// does not exist must never displace one that does. But
/// `failedJobsHistoryLimit` only counts `Failed`, so without this an hourly
/// schedule over a static PVC accrues 24 `Unchanged` CRs a day, forever (#351).
///
/// They carry no kopia manifest, so deleting one reclaims nothing and risks
/// nothing; their only value is the observability of "the schedule ran and
/// found nothing to do". Bounded by the flat `failedJobsHistoryLimit` default
/// rather than a new knob, and applied here — over the policy's `CONFIG_LABEL`
/// children — so manual `kubectl kopiur snapshot now` runs are bounded too, not
/// just scheduled ones.
pub fn unchanged_snapshots_to_prune(
    backups: &[Snapshot],
    limit: u32,
    policy_is_multi: bool,
) -> Vec<String> {
    use kopiur_api::SnapshotPhase;
    // Bucketed by source (and, for a multi-repo policy, the repository pin),
    // exactly like `backups_to_delete` above and for the same reason: a flat
    // bound over a 20-PVC fan-out would keep 10 rows TOTAL, so most volumes
    // would retain no record that the schedule ran at all, and every pass
    // would churn ~10 finalizer-guarded deletes.
    let mut buckets: BTreeMap<String, Vec<&Snapshot>> = BTreeMap::new();
    for s in backups.iter().filter(|s| {
        s.status.as_ref().and_then(|st| st.phase.as_ref()) == Some(&SnapshotPhase::Unchanged)
            && s.metadata.deletion_timestamp.is_none()
    }) {
        buckets
            .entry(retention_group_key(s, policy_is_multi))
            .or_default()
            .push(s);
    }
    buckets
        .into_values()
        .flat_map(|mut rows| {
            // Newest first; an unknown terminal time sorts last (oldest) →
            // pruned first.
            rows.sort_by_key(|s| std::cmp::Reverse(snapshot_end_or_creation(s)));
            rows.into_iter()
                .skip(limit as usize)
                .filter_map(|s| s.metadata.name.clone())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// **Pure.** The failed MANUAL Snapshots to prune: everything past the newest
/// `limit` per repository, by the exact rule a schedule applies to its own
/// failures ([`crate::snapshot_schedule::failed_rows_to_prune`] — artifact-
/// owning and terminating rows are never selected).
///
/// A schedule bounds the failures it fires (`failedJobsHistoryLimit`), but a
/// manual run (`kubectl kopiur snapshot now`, a GitOps-applied `Snapshot`)
/// carries no schedule label, so no schedule ever counted it: failed manual
/// runs accumulated without bound, against the locked "failures are bounded by
/// a flat `failedJobsHistoryLimit`" contract (#695). Bounded here, over the
/// policy's `CONFIG_LABEL` children, by the flat default — exactly how the
/// `Unchanged` rows above are bounded for the same reason.
///
/// Only rows whose origin is `Manual` AND that carry no schedule label are
/// this bound's business. Scheduled rows belong to their schedule's own
/// (configurable) limit; discovered/adopted/replicated rows are catalog history
/// and never `Failed` runs of this policy. Exhaustive over [`Origin`] so a new
/// origin must say which bound owns it.
pub fn manual_failed_snapshots_to_prune(backups: &[Snapshot], limit: u32) -> Vec<String> {
    let manual = backups.iter().filter(|s| {
        let manual_origin = match crate::snapshot::resolve_origin(s) {
            Some(kopiur_api::Origin::Manual) => true,
            Some(
                kopiur_api::Origin::Scheduled
                | kopiur_api::Origin::Discovered
                | kopiur_api::Origin::Adopted
                | kopiur_api::Origin::Replicated,
            )
            | None => false,
        };
        manual_origin && !s.labels().contains_key(kopiur_api::consts::SCHEDULE_LABEL)
    });
    crate::snapshot_schedule::failed_rows_to_prune(manual, limit)
}

/// Upper bound on spec-pin backfill patches issued per reconcile pass — keeps
/// a thousand-child policy's single→multi edit from turning one reconcile into
/// a thousand-write burst; the steady requeue drains the rest.
const PIN_BACKFILL_BATCH: usize = 50;

/// **Pure.** The single→multi edit backfill decision (#368): which existing
/// produced children of a NOW-multi-repo policy should get `spec.repository`
/// patched on, and with what. Rows in → `(name, spec merge-patch body)` out;
/// the reconciler executes them (bounded by [`PIN_BACKFILL_BATCH`]).
///
/// A row is selected iff it has a `policyRef` (produced/adopted — discovered
/// rows have no recipe), NO `spec.repository` pin yet, IS NOT terminating, and
/// its `status.resolved.repository` names the repository it actually ran
/// against — that run-time pin is controller-written truth, so promoting it to
/// the spec pin is a record of fact, not a guess. Rows with NEITHER pin stay
/// unpinned (the ""-repo retention bucket) and age out — their repository is
/// genuinely unknowable and is never invented. Idempotent: once patched, the
/// spec pin exists and the row is never selected again.
///
/// The patch body is a JSON merge over `spec` carrying only `repository`
/// (already normalized — the run-time pin is written normalized), applied via
/// SSA under a dedicated field manager so this backfill owns exactly that one
/// field and can never shed or clobber the minting manager's other spec fields.
pub fn repository_pin_backfill_patches(backups: &[Snapshot]) -> Vec<(String, serde_json::Value)> {
    backups
        .iter()
        .filter(|b| {
            b.spec.policy_ref.is_some()
                && b.spec.repository.is_none()
                && b.metadata.deletion_timestamp.is_none()
        })
        .filter_map(|b| {
            let pinned = b.status.as_ref()?.resolved.as_ref()?.repository.as_ref()?;
            Some((
                b.metadata.name.clone()?,
                serde_json::json!({ "spec": { "repository": pinned } }),
            ))
        })
        .take(PIN_BACKFILL_BATCH)
        .collect()
}

/// **Pure.** Restrict a prune-execution set to rows the reconciler can act on
/// while part of a multi-repo policy's fleet is down (#368 M10).
///
/// `all_ready` short-circuits to the full set — which is every single-repo
/// pass that reaches pruning at all (a not-ready single repo parks earlier),
/// so the classic shape is byte-identical. With a not-ready subset, only rows
/// whose mint-time pin (`spec.repository`) names a READY repository execute: a
/// delete fires the Snapshot finalizer, which contacts the row's repository —
/// against a down repo that just parks the row in `Deleting`. Unpinned rows
/// (pre-fan-out history whose repository is not knowable from the spec) are
/// deferred too, conservatively. Deferred rows are simply re-selected by the
/// next pass once their repository recovers — GFS selection is deterministic.
fn executable_prunes(
    selected: Vec<String>,
    backups: &[Snapshot],
    ready_keys: &std::collections::BTreeSet<String>,
    all_ready: bool,
) -> Vec<String> {
    if all_ready {
        return selected;
    }
    use std::collections::HashMap;
    let by_name: HashMap<&str, &Snapshot> = backups
        .iter()
        .filter_map(|b| b.metadata.name.as_deref().map(|n| (n, b)))
        .collect();
    selected
        .into_iter()
        .filter(|name| {
            by_name.get(name.as_str()).is_some_and(|b| {
                b.spec.repository.as_ref().is_some_and(|pin| {
                    let ns = b.namespace().unwrap_or_default();
                    ready_keys.contains(&kopiur_api::common::repo_key(pin, &ns))
                })
            })
        })
        .collect()
}

/// The policy's targets that are held out of the ready subset, split by WHY
/// (#689): not Ready (a fault to repair) vs suspended (a deliberate pause to
/// lift). Keys are normalized [`kopiur_api::common::repo_key`]s, in spec order.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct HeldRepositories {
    not_ready: Vec<String>,
    suspended: Vec<String>,
}

impl HeldRepositories {
    /// Record one target's availability; `true` = it joins the ready subset.
    /// Exhaustive over [`io::RepositoryAvailability`].
    fn record(&mut self, availability: io::RepositoryAvailability, key: String) -> bool {
        match availability {
            io::RepositoryAvailability::Available => true,
            io::RepositoryAvailability::NotReady => {
                self.not_ready.push(key);
                false
            }
            io::RepositoryAvailability::Suspended => {
                self.suspended.push(key);
                false
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.not_ready.is_empty() && self.suspended.is_empty()
    }

    /// The `Ready=False` reason while something is held: `RepositorySuspended`
    /// only when every held repository is suspended (nothing is broken, it is
    /// all a pause); any not-Ready repository keeps `RepositoryNotReady`.
    fn ready_reason(&self) -> &'static str {
        if self.not_ready.is_empty() && !self.suspended.is_empty() {
            crate::consts::REPOSITORY_SUSPENDED_REASON
        } else {
            crate::consts::REPOSITORY_NOT_READY_REASON
        }
    }
}

/// **Pure.** The actionable message for the `RepositoriesReady=False` gate,
/// naming every held repository and why. Deterministic (spec order) so the
/// guarded status write stays a no-op while the hold persists.
fn policy_repo_gate_message(held: &HeldRepositories) -> String {
    let mut parts = Vec::new();
    if !held.not_ready.is_empty() {
        parts.push(format!(
            "repository(ies) not Ready: {}. Work against them waits until they recover",
            held.not_ready.join(", ")
        ));
    }
    if !held.suspended.is_empty() {
        parts.push(format!(
            "repository(ies) suspended (spec.suspend: true): {}. Work against them waits \
             until they are unsuspended (Fix: set spec.suspend: false)",
            held.suspended.join(", ")
        ));
    }
    format!("{}; available repositories keep going.", parts.join("; "))
}

/// **Pure.** The `status.repositorySummary` print-column value (#368 B1): the
/// comma-joined repository names — the one name for the single-repo shape —
/// capped near a kubectl column width with a ` +N` overflow marker.
pub fn repository_summary_string(names: &[&str]) -> String {
    const CAP: usize = 63;
    let mut out = String::new();
    let mut included = 0usize;
    for (i, n) in names.iter().enumerate() {
        let candidate = if out.is_empty() {
            (*n).to_string()
        } else {
            format!("{out}, {n}")
        };
        let remaining_after = names.len() - i - 1;
        let suffix = if remaining_after > 0 {
            format!(" +{remaining_after}").len()
        } else {
            0
        };
        // The first name always renders (a DNS-1123 name fits the cap alone).
        if i > 0 && candidate.len() + suffix > CAP {
            break;
        }
        out = candidate;
        included = i + 1;
    }
    let more = names.len() - included;
    if more > 0 {
        format!("{out} +{more}")
    } else {
        out
    }
}

/// **Pure.** Whether THIS repository holds a verifiable snapshot from this
/// policy — the per-repo #168 verification-gate input for the multi-repo
/// shape: a retention-visible (`Succeeded` + provenance) row whose mint-time
/// pin names the repository. Unpinned successes (pre-fan-out history) count
/// for NO repo — their repository is not knowable from the spec, and unlocking
/// a repo with no snapshot would only mint a mover Job that fails "no snapshot
/// to verify"; the spec-pin backfill converges old rows onto pins quickly, and
/// the discovered-row probe covers adopted repositories meanwhile.
fn multi_repo_has_success(backups: &[Snapshot], repo_key: &str) -> bool {
    backups.iter().any(|b| {
        retention_view(b).is_some()
            && b.spec.repository.as_ref().is_some_and(|pin| {
                let ns = b.namespace().unwrap_or_default();
                kopiur_api::common::repo_key(pin, &ns) == repo_key
            })
    })
}

/// **Pure.** The kopia source path a child `Snapshot` actually backed up,
/// derived exactly the way the backup side derived it
/// ([`kopiur_api::expand::effective_source`] + `strategy_for`). `None` when it
/// cannot be derived — a child minted against an older recipe shape, which must
/// never be mistaken for a match.
fn child_kopia_source_path(policy: &SnapshotPolicy, child: &Snapshot) -> Option<String> {
    let eff = kopiur_api::expand::effective_source(policy, child.spec.source.as_ref()).ok()?;
    let strategy = kopiur_api::expand::strategy_for(policy.spec.sources.get(eff.index)?);
    eff.kopia_source_path(strategy)
}

/// **Pure.** Whether a SUCCEEDED child of this policy already covers
/// `member_path` — the PER-MEMBER #168 verification gate (#456).
///
/// Per member, not per policy: a PVC that joins the selector LATER has no
/// snapshot of its own, and unlocking it because a SIBLING succeeded reopens
/// exactly the #456 false pass — its quick verify would filter on a path with
/// no manifests, match zero and exit 0.
///
/// `repo_key` narrows to one repository for a multi-repo policy (a child counts
/// only for the repository its `spec.repository` pin names, same rule as
/// [`multi_repo_has_success`]).
fn member_has_success(
    policy: &SnapshotPolicy,
    backups: &[Snapshot],
    repo_key: Option<&str>,
    member_path: &str,
) -> bool {
    backups.iter().any(|b| {
        if retention_view(b).is_none() {
            return false;
        }
        if let Some(key) = repo_key {
            let ns = b.namespace().unwrap_or_default();
            let pinned_here = b
                .spec
                .repository
                .as_ref()
                .is_some_and(|pin| kopiur_api::common::repo_key(pin, &ns) == key);
            if !pinned_here {
                return false;
            }
        }
        child_kopia_source_path(policy, b).as_deref() == Some(member_path)
    })
}

/// The terminal ordering key for a Snapshot: `status.timing.endTime`, falling
/// back to `metadata.creationTimestamp`.
fn snapshot_end_or_creation(b: &Snapshot) -> Option<DateTime<Utc>> {
    b.status
        .as_ref()
        .and_then(|s| s.timing.as_ref())
        .and_then(|t| t.end_time.as_deref())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| {
            b.creation_timestamp()
                .and_then(|t| DateTime::<Utc>::from_timestamp(t.0.as_second(), 0))
        })
}

/// **Pure.** Split the GFS-`selected` deletion set against the LIVE objects into
/// `(to_delete, to_stamp_only)`:
///
/// - `to_delete`: selected AND NOT terminating — the normal prune: stamp
///   `pruned-by: retention` then delete.
/// - `to_stamp_only`: selected AND terminating AND MISSING a valid `pruned-by`
///   annotation — an old-operator prune wave that was `kubectl delete`d before
///   this code stamped a discriminator. Stamp the annotation ONLY (no delete —
///   it is already terminating) so its finalizer reclassifies as a prune and
///   DRAINS without a human ack, instead of being held as an external deletion.
/// - A selected + terminating CR that ALREADY carries a valid `pruned-by` is in
///   NEITHER set (nothing to do — it is already draining correctly).
///
/// A selected name absent from `backups` (already gone) is skipped.
pub fn partition_retention_prune(
    backups: &[Snapshot],
    selected: &[String],
) -> (Vec<String>, Vec<String>) {
    use std::collections::HashMap;
    let by_name: HashMap<&str, &Snapshot> = backups
        .iter()
        .filter_map(|b| b.metadata.name.as_deref().map(|n| (n, b)))
        .collect();
    let mut to_delete = Vec::new();
    let mut to_stamp_only = Vec::new();
    for name in selected {
        let Some(b) = by_name.get(name.as_str()) else {
            continue;
        };
        if b.metadata.deletion_timestamp.is_none() {
            to_delete.push(name.clone());
        } else if crate::snapshot::pruned_by(b.annotations()).is_none() {
            to_stamp_only.push(name.clone());
        }
    }
    (to_delete, to_stamp_only)
}

/// The plan for cascading a `SnapshotPolicy` deletion onto the `Snapshot` CRs
/// carrying its config label, executed by [`handle_policy_deletion`] (the
/// [`POLICY_CLEANUP_FINALIZER`](crate::consts::POLICY_CLEANUP_FINALIZER) body).
/// **Pure** — no IO, no repository contact of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyCascadePlan {
    /// `PolicyDeletePolicy::Retain`, live children: stamp `pruned-by:
    /// policy-cascade` then delete the CR (the kopia snapshot is NEVER
    /// touched — the stamp is what routes the Snapshot finalizer to
    /// [`crate::snapshot::DeletionPlan::RetainSnapshotOnPolicyDelete`] instead
    /// of a real repository delete, even when the Snapshot's own
    /// `deletionPolicy` is `Delete`).
    pub stamp_and_delete: Vec<String>,
    /// `PolicyDeletePolicy::Retain`, terminating children with NO valid
    /// `pruned-by` stamp: an in-flight external (or breaker-held) deletion,
    /// reclassified into a quiet retain drain by stamping the annotation ONLY
    /// (already terminating — there is nothing left to delete). This is the
    /// finalizer-release guarantee: a breaker-held terminating child must
    /// resolve to "no work" here, or the M3 policy finalizer would wedge
    /// forever waiting on a mass-deletion ack that will never come once the
    /// policy itself is gone.
    pub stamp_only: Vec<String>,
    /// `PolicyDeletePolicy::Delete`, live children: a bare UNSTAMPED delete —
    /// each child's own `deletionPolicy` applies as an ordinary EXTERNAL
    /// deletion, subject to the per-repository mass-deletion breaker. NEVER
    /// stamped: stamping here would launder an external-classified deletion
    /// past the breaker.
    pub delete_only: Vec<String>,
}

/// **Pure.** Decide how a `SnapshotPolicy` deletion cascades onto its
/// `children` `Snapshot` CRs under the policy's effective `mode`
/// ([`kopiur_api::snapshot_policy::effective_on_policy_delete`]).
///
/// Rules, in order:
/// 1. **Origin filter** (exhaustive over [`Origin`], status-first via
///    [`crate::snapshot::resolve_origin`]): `Discovered` is NEVER included in
///    any set — a hand-labeled discovered CR must not churn just because a
///    policy it merely resembles was deleted. `Replicated` and
///    unparseable-origin rows are excluded too (see [`cascade_eligible`]).
///    `Adopted | Scheduled | Manual` are cascaded — all three are
///    operator-managed rows.
/// 2. **Terminating exclusion**: only a child with
///    `metadata.deletionTimestamp.is_none()` (live) may enter
///    `stamp_and_delete` or `delete_only`. A terminating child is handled by
///    `stamp_only` (Retain mode, unstamped) or left alone entirely (every
///    other case) — never re-deleted.
/// 3. **Exhaustive match on `(terminating, mode)`** (2×2, no catch-all):
///    - `(live, Retain)` → `stamp_and_delete`.
///    - `(live, Delete)` → `delete_only`.
///    - `(terminating, Retain)` → `stamp_only` iff no valid `pruned-by` stamp
///      is already present (an already-stamped terminating child is already
///      draining correctly — nothing to do).
///    - `(terminating, Delete)` → nothing (already terminating; `Delete` mode
///      never stamps).
pub fn plan_policy_cascade(children: &[Snapshot], mode: PolicyDeletePolicy) -> PolicyCascadePlan {
    let mut plan = PolicyCascadePlan::default();
    for child in children {
        if cascade_eligible(child) {
            classify_policy_cascade_child(child, mode, &mut plan);
        }
    }
    plan
}

/// Step 1 of [`plan_policy_cascade`]: exhaustive over [`Origin`].
/// `Discovered` is excluded — the operator did not create that kopia snapshot
/// and must never churn it on a policy's say-so. `Replicated` is excluded for
/// the sibling reason: a dest-side copy CR belongs to its
/// `SnapshotReplication` (it carries no `policyRef` and never earns the config
/// label), so no `SnapshotPolicy` deletion may cascade onto it. An
/// unparseable origin marker (`None`) is excluded conservatively — never
/// churn a row this build cannot classify.
fn cascade_eligible(child: &Snapshot) -> bool {
    match crate::snapshot::resolve_origin(child) {
        Some(Origin::Discovered | Origin::Replicated) | None => false,
        Some(Origin::Adopted | Origin::Scheduled | Origin::Manual) => true,
    }
}

/// Steps 2-3 of [`plan_policy_cascade`]: exhaustive over `(terminating,
/// mode)` for one already-eligible child.
fn classify_policy_cascade_child(
    child: &Snapshot,
    mode: PolicyDeletePolicy,
    plan: &mut PolicyCascadePlan,
) {
    let name = child.name_any();
    let terminating = child.metadata.deletion_timestamp.is_some();
    match (terminating, mode) {
        (false, PolicyDeletePolicy::Retain) => plan.stamp_and_delete.push(name),
        (false, PolicyDeletePolicy::Delete) => plan.delete_only.push(name),
        (true, PolicyDeletePolicy::Retain) => {
            if crate::snapshot::pruned_by(child.annotations()).is_none() {
                plan.stamp_only.push(name);
            }
        }
        (true, PolicyDeletePolicy::Delete) => {}
    }
}

/// Cap on combined cascade actions ([`PolicyCascadePlan::stamp_and_delete`] +
/// [`PolicyCascadePlan::stamp_only`] + [`PolicyCascadePlan::delete_only`])
/// executed by [`handle_policy_deletion`] in a single reconcile pass, so a
/// policy with a very large child population can't balloon one reconcile's
/// IO. Each pass re-LISTs and re-plans, so remaining work is simply picked up
/// on the next pass.
const POLICY_CASCADE_BATCH: usize = 50;

/// One pass's execution slice of a [`PolicyCascadePlan`]: which prefix of each
/// set to act on, in preference order (`stamp_and_delete`, then `stamp_only`,
/// then `delete_only`), capped at `cap` combined actions. **Pure** — split out
/// so the batching/ordering itself is unit-tested without a cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PolicyCascadeBatch<'a> {
    stamp_and_delete: &'a [String],
    stamp_only: &'a [String],
    delete_only: &'a [String],
}

/// **Pure.** See [`PolicyCascadeBatch`].
fn slice_policy_cascade_batch(plan: &PolicyCascadePlan, cap: usize) -> PolicyCascadeBatch<'_> {
    let sd_take = plan.stamp_and_delete.len().min(cap);
    let so_take = plan.stamp_only.len().min(cap - sd_take);
    let do_take = plan.delete_only.len().min(cap - sd_take - so_take);
    PolicyCascadeBatch {
        stamp_and_delete: &plan.stamp_and_delete[..sd_take],
        stamp_only: &plan.stamp_only[..so_take],
        delete_only: &plan.delete_only[..do_take],
    }
}

/// Thin IO: execute one pass's [`slice_policy_cascade_batch`] over `plan`
/// (capped at [`POLICY_CASCADE_BATCH`]). Every step is idempotent and
/// 404-tolerant, so a crash mid-pass simply re-runs safely on the next
/// reconcile. Each set's action is its own tiny helper (complexity ratchet:
/// keeps this orchestrator a flat sequence of calls).
async fn execute_policy_cascade_pass(
    ctx: &Context,
    backup_api: &Api<Snapshot>,
    namespace: &str,
    plan: &PolicyCascadePlan,
) -> Result<()> {
    let batch = slice_policy_cascade_batch(plan, POLICY_CASCADE_BATCH);
    execute_stamp_and_delete(ctx, backup_api, namespace, batch.stamp_and_delete).await?;
    execute_stamp_only(backup_api, namespace, batch.stamp_only).await?;
    execute_delete_only(ctx, backup_api, namespace, batch.delete_only).await?;
    Ok(())
}

/// `PolicyCascadeBatch::stamp_and_delete` half of [`execute_policy_cascade_pass`]:
/// stamp `pruned-by: policy-cascade` then delete (Retain mode).
async fn execute_stamp_and_delete(
    ctx: &Context,
    backup_api: &Api<Snapshot>,
    namespace: &str,
    names: &[String],
) -> Result<()> {
    for cr_name in names {
        io::annotate_then_delete_snapshot(backup_api, cr_name, PrunedBy::PolicyCascade).await?;
        ctx.metrics
            .inc_policy_cascade_children_deleted(namespace, PolicyCascadeMode::Retain);
        tracing::info!(namespace, snapshot = %cr_name, "policy cascade: deleted Snapshot CR, kept its kopia snapshot (Retain)");
    }
    Ok(())
}

/// `PolicyCascadeBatch::stamp_only` half of [`execute_policy_cascade_pass`]:
/// reclassify an in-flight terminating child (no delete — it is already
/// terminating). Not counted by `kopiur_policy_cascade_children_deleted` (see
/// its description) since nothing is deleted here.
async fn execute_stamp_only(
    backup_api: &Api<Snapshot>,
    namespace: &str,
    names: &[String],
) -> Result<()> {
    for cr_name in names {
        io::stamp_pruned_by(backup_api, cr_name, PrunedBy::PolicyCascade).await?;
        tracing::info!(namespace, snapshot = %cr_name, "policy cascade: marked a Snapshot that was already being deleted");
    }
    Ok(())
}

/// `PolicyCascadeBatch::delete_only` half of [`execute_policy_cascade_pass`]:
/// a bare unstamped delete (Delete mode, external classification).
async fn execute_delete_only(
    ctx: &Context,
    backup_api: &Api<Snapshot>,
    namespace: &str,
    names: &[String],
) -> Result<()> {
    for cr_name in names {
        io::delete_snapshot(backup_api, cr_name).await?;
        ctx.metrics
            .inc_policy_cascade_children_deleted(namespace, PolicyCascadeMode::Delete);
        tracing::info!(namespace, snapshot = %cr_name, "policy cascade: deleted Snapshot CR (Delete)");
    }
    Ok(())
}

/// Drive the `SnapshotPolicy` deletion-cascade finalizer body: LIST this
/// policy's `Snapshot` children (by [`CONFIG_LABEL`]), plan the cascade via
/// [`plan_policy_cascade`], execute one pass ([`execute_policy_cascade_pass`]),
/// and release the finalizer once a pass's plan is **entirely empty** (no
/// `stamp_and_delete`, `stamp_only`, or `delete_only` work at all).
///
/// A plan whose ONLY work is `stamp_only` still executes-then-requeues rather
/// than releasing in the same pass: the next pass re-LISTs, observes those
/// children now stamped (so `classify_policy_cascade_child`'s `(terminating,
/// Retain)` arm no longer selects them — a valid `pruned-by` stamp is already
/// present), and its plan is then genuinely empty, releasing at that point.
/// This costs at most one extra ~2s pass and is what keeps a breaker-held
/// terminating child from EVER wedging finalizer removal — M2's planner
/// already guarantees such a child produces no `stamp_and_delete`/`delete_only`
/// work, so this never waits on a mass-deletion ack that will never come once
/// the policy itself is gone.
async fn handle_policy_deletion(
    ctx: &Context,
    api: &Api<SnapshotPolicy>,
    config: &SnapshotPolicy,
    namespace: &str,
    name: &str,
) -> Result<Action> {
    // Nothing to clean up if our finalizer isn't present (e.g. a CR created
    // and deleted before this version's finalizer was ever stamped).
    if !config
        .finalizers()
        .iter()
        .any(|f| f == POLICY_CLEANUP_FINALIZER)
    {
        return Ok(Action::await_change());
    }

    // Central verification Jobs and cache PVCs carry no owner reference (they
    // live in the operator namespace), so the garbage collector never reaches
    // them.
    if let Ok(central) = io::central_namespace(
        ctx.operator_namespace.as_deref(),
        matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_)),
    ) {
        let uid = config.uid().unwrap_or_default();
        io::reap_central_policy_jobs(&ctx.client, &central, &uid).await?;
        io::reap_central_policy_cache_pvcs(&ctx.client, &central, &uid).await?;
    }

    let backup_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    let lp = ListParams::default().labels(&format!("{CONFIG_LABEL}={name}"));
    let children = backup_api.list(&lp).await?.items;
    let mode =
        kopiur_api::snapshot_policy::effective_on_policy_delete(config.spec.deletion.as_ref());
    let plan = plan_policy_cascade(&children, mode);

    if plan.stamp_and_delete.is_empty() && plan.stamp_only.is_empty() && plan.delete_only.is_empty()
    {
        io::remove_finalizer(api, config, POLICY_CLEANUP_FINALIZER).await?;
        tracing::info!(policy = %name, ?mode, "policy deletion cascade complete; finalizer released");
        return Ok(Action::await_change());
    }

    tracing::info!(
        policy = %name,
        ?mode,
        stamp_and_delete = plan.stamp_and_delete.len(),
        stamp_only = plan.stamp_only.len(),
        delete_only = plan.delete_only.len(),
        "policy deletion cascade: executing pass"
    );
    execute_policy_cascade_pass(ctx, &backup_api, namespace, &plan).await?;
    Ok(Action::requeue(std::time::Duration::from_secs(2)))
}

/// Count the most-recent run of consecutive `Failed` backups before the latest
/// `Succeeded` one (the store-backed `kopiur_snapshot_consecutive_failures`
/// gauge, derived per policy from the Snapshot store in
/// `crate::metrics::Metrics::register_resource_observers`). Only terminal
/// backups (Succeeded/Failed) count; ordering is by `endTime` (falling back to
/// the CR creation time). Pure. ADR §4.13.
pub fn consecutive_failures<'a>(backups: impl IntoIterator<Item = &'a Snapshot>) -> i64 {
    use kopiur_api::SnapshotPhase;
    let terminal_time = |b: &Snapshot| -> Option<(DateTime<Utc>, SnapshotPhase)> {
        let status = b.status.as_ref()?;
        let phase = status.phase.clone()?;
        // Exhaustive, NOT `SnapshotPhase::is_terminal()`: a streak is about RUNS,
        // so `Discovered` (terminal, but never a run of this policy) is
        // deliberately excluded — the sets differ.
        let counts_toward_streak = match phase {
            SnapshotPhase::Succeeded | SnapshotPhase::Failed | SnapshotPhase::Unchanged => true,
            SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered => false,
            // A phase this build cannot read is neither a success nor a
            // failure; keeping it out leaves the streak on known evidence only.
            SnapshotPhase::Unknown(_) => false,
        };
        if !counts_toward_streak {
            return None;
        }
        let t = status
            .timing
            .as_ref()
            .and_then(|t| t.end_time.as_deref())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .or_else(|| {
                b.creation_timestamp()
                    .and_then(|t| DateTime::<Utc>::from_timestamp(t.0.as_second(), 0))
            })?;
        Some((t, phase))
    };
    let mut terminal: Vec<(DateTime<Utc>, SnapshotPhase)> =
        backups.into_iter().filter_map(terminal_time).collect();
    // Newest first.
    terminal.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    let mut n = 0;
    for (_, phase) in terminal {
        match phase {
            SnapshotPhase::Failed => n += 1,
            // `Unchanged` breaks the streak exactly like `Succeeded`: a run that
            // read the source and found it identical is proof the backup path
            // works. Letting it fall through to a `_ => {}` wildcard would leave
            // the streak frozen at its last value, so `KopiurBackupFailing`
            // could never clear for a policy that recovered and then went quiet.
            SnapshotPhase::Succeeded | SnapshotPhase::Unchanged => break,
            // Unreachable: `terminal_time` already filtered these out. Named
            // rather than `_ =>` so the filter and this match must be updated
            // together when a phase is added.
            SnapshotPhase::Pending
            | SnapshotPhase::Running
            | SnapshotPhase::Deleting
            | SnapshotPhase::Discovered
            | SnapshotPhase::Unknown(_) => {}
        }
    }
    n
}

/// Parse an RFC3339 timestamp (e.g. `status.lastVerified`) to Unix seconds for
/// the `kopiur_snapshot_verified_timestamp_seconds` gauge. `None` on a malformed
/// value so a bad timestamp simply leaves the gauge unset rather than crashing.
///
/// Shared with the Restore reconciler, which re-derives
/// `kopiur_restore_duration_seconds` from its pinned status timing the same way.
pub(crate) fn rfc3339_unix_secs(s: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp())
}

/// Reconcile a `SnapshotPolicy`.
#[tracing::instrument(skip(config, ctx), fields(kind = "SnapshotPolicy", namespace = %config.namespace().unwrap_or_default(), name = %config.name_any()))]
pub async fn reconcile(config: Arc<SnapshotPolicy>, ctx: Arc<Context>) -> Result<Action> {
    // A dispatched reconcile is proof the SnapshotPolicy reflector completed its
    // initial LIST (the applier gates reconciles on `store.wait_until_ready()`),
    // so the `fetch_policy` point-read kernel may serve from `ctx.config_store`
    // from here on. The RELIABLE synced signal — see `Context::mark_config_synced`.
    ctx.mark_config_synced();
    let start = std::time::Instant::now();
    // The cache reset does not depend on the rest of the reconcile (a policy
    // whose repository is missing can still drop its cache), and while one is
    // pending the policy comes back for it on a short cadence.
    let reset = cache_reset_step(&config, &ctx).await;
    let result = reconcile_inner(&config, &ctx).await;
    ctx.metrics
        .record_reconcile("SnapshotPolicy", start.elapsed().as_secs_f64());
    match (reset, result) {
        (Ok(CacheReset::Pending), Ok(_)) => Ok(Action::requeue(CACHE_RESET_RETRY)),
        (Err(e), Ok(_)) => Err(e),
        (_, result) => result,
    }
}

/// How soon a policy with a pending cache reset is reconciled again: the reset
/// continues when the grace period of its claims is over, or when a mover Job
/// that mounts one of them finishes, and no watch reports either.
const CACHE_RESET_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// Where a cache reset stands after one reconcile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheReset {
    /// No request, or the request is done.
    Settled,
    /// The claims are retired, and at least one is still kept.
    Pending,
}

/// Run [`honor_cache_reset`] for a live policy. A policy that is being deleted
/// has its claims deleted by its finalizer.
async fn cache_reset_step(config: &SnapshotPolicy, ctx: &Context) -> Result<CacheReset> {
    let (Some(namespace), None) = (config.namespace(), &config.metadata.deletion_timestamp) else {
        return Ok(CacheReset::Settled);
    };
    let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), &namespace);
    honor_cache_reset(ctx, &api, config, &namespace, &config.name_any()).await
}

/// `reconcile_inner`'s deletion/finalizer front-matter, extracted to a single
/// call (complexity ratchet: `reconcile_inner` only gains calls). `Some(action)`
/// means the caller must return it immediately without reconciling further;
/// `None` means the policy is live and finalized — proceed as normal.
async fn handle_policy_lifecycle(
    ctx: &Context,
    api: &Api<SnapshotPolicy>,
    config: &SnapshotPolicy,
    namespace: &str,
    name: &str,
) -> Result<Option<Action>> {
    if config.metadata.deletion_timestamp.is_some() {
        return Ok(Some(
            handle_policy_deletion(ctx, api, config, namespace, name).await?,
        ));
    }
    // Ensure the cleanup finalizer before anything else runs, so the deletion
    // branch above is guaranteed to observe it later.
    if io::ensure_finalizer(api, config, POLICY_CLEANUP_FINALIZER).await? {
        return Ok(Some(Action::requeue(std::time::Duration::from_secs(1))));
    }
    Ok(None)
}

/// The cache-reset request on `config` that has not been acted on yet: the value
/// of [`kopiur_api::consts::CACHE_RESET_REQUESTED_ANNOTATION`], unless
/// `status.cache.resetRequestHonored` already holds it. Pure.
fn pending_cache_reset(config: &SnapshotPolicy) -> Option<&str> {
    let requested = config
        .annotations()
        .get(kopiur_api::consts::CACHE_RESET_REQUESTED_ANNOTATION)?;
    let honored = config
        .status
        .as_ref()
        .and_then(|s| s.cache.as_ref())
        .and_then(|c| c.reset_request_honored.as_deref());
    (honored != Some(requested.as_str())).then_some(requested.as_str())
}

/// Act on a pending cache-reset request ([`pending_cache_reset`]): delete every
/// persistent cache PVC of this policy, beside it and in the operator
/// namespace, then record the request as honored. The claims are retired
/// first and deleted after a grace period, once no unfinished mover Job mounts
/// them ([`crate::cache_sweep::retire_and_delete`]), so the request stays
/// [`CacheReset::Pending`] for at least that long. A run that starts in
/// between uses a per-run volume ([`io::CachePvcClaim::Terminating`]).
///
/// The request exists for central claims, which the policy's author cannot
/// delete. It covers the in-namespace ones too, so it means one thing whatever
/// the repository's `execution.mode` is.
async fn honor_cache_reset(
    ctx: &Context,
    api: &Api<SnapshotPolicy>,
    config: &SnapshotPolicy,
    namespace: &str,
    name: &str,
) -> Result<CacheReset> {
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;
    let Some(requested) = pending_cache_reset(config) else {
        return Ok(CacheReset::Settled);
    };
    let uid = config.uid().unwrap_or_default();
    let mut claims = Vec::new();
    if let Ok(central) = io::central_namespace(
        ctx.operator_namespace.as_deref(),
        matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_)),
    ) {
        let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), &central);
        let ours = ListParams::default().labels(&format!("{}={uid}", io::CENTRAL_POLICY_UID_LABEL));
        for pvc in pvcs.list(&ours).await?.items {
            claims.push((pvcs.clone(), pvc));
        }
    }
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(ctx.client.clone(), namespace);
    let caches = ListParams::default().labels(&format!(
        "{}={}",
        io::CACHE_PVC_COMPONENT_LABEL,
        io::CACHE_PVC_COMPONENT
    ));
    for pvc in pvcs.list(&caches).await?.items {
        if crate::cache_sweep::is_in_namespace_cache_of(&pvc, &uid) {
            claims.push((pvcs.clone(), pvc));
        }
    }
    // A claim is not deleted from under a mover: it is retired, kept for a
    // grace period, and deleted once no unfinished Job mounts it.
    let retirement =
        crate::cache_sweep::retire_and_delete(&ctx.client, &claims, Utc::now().timestamp()).await?;
    if retirement.waiting > 0 {
        io::publish_normal_event(
            ctx,
            config,
            "CacheResetPending",
            "Delete",
            "A cache reset was requested. No new run mounts the persistent kopia cache PVCs of \
             this SnapshotPolicy any more. Kopiur deletes each one a minute after that, or \
             when the mover Job that still mounts it finishes.",
        )
        .await;
        return Ok(CacheReset::Pending);
    }
    io::patch_status(
        api,
        name,
        serde_json::json!({ "cache": { "resetRequestHonored": requested } }),
    )
    .await?;
    io::publish_normal_event(
        ctx,
        config,
        "CacheReset",
        "Delete",
        "Deleted this SnapshotPolicy's persistent kopia cache PVCs, as the \
         cache-reset-requested-at annotation asked. The next run creates them again and starts \
         with an empty cache. No backup data is lost.",
    )
    .await;
    tracing::info!(policy = %name, %namespace, "reset the persistent mover cache on request");
    Ok(CacheReset::Settled)
}

async fn reconcile_inner(config: &SnapshotPolicy, ctx: &Context) -> Result<Action> {
    let errs = validate::validate_backup_config(&config.spec);
    if let Some(first) = errs.into_iter().next() {
        return Err(Error::Validation(first.to_string()));
    }
    // Every repository this recipe targets: one for the classic single-repo
    // shape, 1-8 for the multi-repository fan-out. The neither/both shapes come
    // back as the exactly-one-of validation error (defensive re-check — the
    // validator above already refused them).
    let repo_targets: Vec<&RepositoryRef> = match kopiur_api::policy_repositories(&config.spec)
        .map_err(|e| Error::Validation(e.to_string()))?
    {
        kopiur_api::PolicyRepositories::Single(r) => vec![r],
        kopiur_api::PolicyRepositories::Multi(rs) => rs.iter().collect(),
    };
    let is_multi = kopiur_api::is_multi_repo(&config.spec);

    let namespace = config
        .namespace()
        .ok_or_else(|| Error::Invariant("SnapshotPolicy has no namespace".into()))?;
    let name = config.name_any();
    let generation = config.metadata.generation;
    let api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), &namespace);

    // Deletion trumps suspend: a suspended policy that is deleted still
    // cascades onto its Snapshot children, so this is checked BEFORE the
    // suspend branch below.
    if let Some(action) = handle_policy_lifecycle(ctx, &api, config, &namespace, &name).await? {
        return Ok(action);
    }

    let existing = config
        .status
        .as_ref()
        .map(|s| s.conditions.clone())
        .unwrap_or_default();
    // Every status write below is guarded against the cached status: this
    // reconciler re-runs on each referenced-repository event (the
    // `repository_to_policies` fan-out), so a steady-state pass must issue zero
    // PATCHes — both to avoid the status-churn self-trigger class and to keep a
    // repo event storm from multiplying into apiserver writes per policy.
    let current = serde_json::to_value(&config.status).ok();

    // §14(e): a suspended SnapshotPolicy is skipped entirely (no identity re-pin, no
    // retention prune). Surface `Ready=False`/`Reconciling=False` so GitOps sees a
    // deliberate pause rather than a hang, then back off long.
    if config.spec.suspend {
        let conditions = io::set_ready(
            &existing,
            generation,
            io::ReadyOutcome::Reconciling,
            "Suspended",
            "SnapshotPolicy is suspended (spec.suspend); skipping retention and backups",
        );
        io::patch_status_if_changed(
            &api,
            &name,
            current.as_ref(),
            serde_json::json!({ "observedGeneration": generation, "conditions": conditions }),
        )
        .await?;
        return Ok(Action::requeue(std::time::Duration::from_secs(300)));
    }

    // 1. Resolve each target repository and the identity UNDER that repository's
    //    CEL `identityDefaults` (the unit of identity is (repo, identity) — a
    //    multi-repo policy legitimately has N identities). This runs on EVERY
    //    reconcile, not just once at admission: it re-renders from the LIVE
    //    repository's `identityDefaults` (ADR-0004 §5) each time, so
    //    `status.resolved` mirrors the current resolution rather than freezing
    //    the first one. What keeps an already-snapshotted policy from silently
    //    re-identifying is the fork guard at admission (`IdentityWouldFork`/
    //    `RepositoryIdentityWouldFork`), not this pin.
    let mut targets: Vec<PolicyRepoTarget> = Vec::with_capacity(repo_targets.len());
    for rref in &repo_targets {
        // Launch-side resolution (identity/retention/verification inputs) —
        // store-backed point read (#382 M2); the deletion cascade keeps the
        // live resolver.
        // Tenancy (#677): admission defers the allowedNamespaces gate when the
        // ClusterRepository did not exist yet, so it is enforced here, before
        // any work against the repository.
        io::ensure_consumer_tenancy(ctx, rref, &namespace).await?;
        let repo = io::resolve_repository_ref_cached(ctx, rref, &namespace).await?;
        let resolved =
            resolve_config_identity(config, &namespace, repo.identity_defaults.as_ref())?;
        targets.push(PolicyRepoTarget {
            rref: (*rref).clone(),
            repo,
            resolved,
        });
    }
    // status.resolved mirror: the single-repo shape pins its one resolution,
    // exactly as before (byte-identical wire — `repositories` elides empty).
    // A multi-repo policy mirrors the per-repo `ResolvedPolicy.repositories`
    // wire (#368 M9/M10): one entry per member carrying the identity resolved
    // under THAT repository's `identityDefaults` — the admission fork guard's
    // per-repo baseline — with the top-level `identity` deliberately absent
    // rather than silently mirroring repository #1's identity as "the" identity.
    let resolved_mirror = resolved_policy_mirror(is_multi, &targets);
    io::patch_status_if_changed(
        &api,
        &name,
        current.as_ref(),
        serde_json::json!({ "resolved": resolved_mirror }),
    )
    .await?;

    // Enumerate this policy's Snapshots BEFORE the repository-readiness gate
    // below: retention (further down) needs the population even while the
    // repository is not Ready. Served from the Snapshot reflector store when
    // synced, live CONFIG_LABEL LIST otherwise (#382 M3 — `io::snapshot_children`
    // filters namespace AND label, C4). The slice is INCLUSIVE of terminating
    // rows (C1 scoping — `own_snapshot_ids_and_history` needs them); the
    // kept-set computation inside `backups_to_delete` applies the exclusion.
    // The `kopiur_snapshot_consecutive_failures` / `kopiur_snapshots_live`
    // gauges are no longer written here — they are store-backed observables derived
    // from the Snapshot reflector store at collection time (M6, #345), which is
    // what freeze-proofs them: they keep updating even when this reconcile stops
    // running (e.g. the repository left `Ready`, exactly when the streak matters
    // most), and a deleted policy's series vanish instead of lingering (#172/#175).
    let backup_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &namespace);
    let backups = io::snapshot_children(ctx, &namespace, CONFIG_LABEL, &name).await?;

    // §2 dependent gating, refined to the READY SUBSET (#368 M10): partition
    // the targets by repository readiness. The ready subset keeps processing
    // (retention, adoption, verification); the not-ready subset is surfaced via
    // the registered structural gate (`RepositoriesReady=False` /
    // `RepositoryNotReady`, `kopiur_api::gates::POLICY_REPOSITORY_NOT_READY_GATE`)
    // so `kubectl kopiur doctor` sees the park (#359). With NO ready repository
    // — which is every not-ready single-repo policy — the reconciler parks
    // exactly as before (Reconciling + 15s requeue), now with the gate as the
    // one condition truth for the block.
    // #689: a SUSPENDED repository is held out of the ready subset too (its
    // phase can still read `Ready`): suspend pauses retention prunes and
    // verification against it, and the gate message names it as suspended.
    let mut ready: Vec<&PolicyRepoTarget> = Vec::new();
    let mut held = HeldRepositories::default();
    for t in &targets {
        let availability = io::repository_availability_cached(ctx, &t.rref, &namespace).await?;
        if held.record(
            availability,
            kopiur_api::common::repo_key(&t.rref, &namespace),
        ) {
            ready.push(t);
        }
    }
    let all_ready = held.is_empty();
    let gate_message = policy_repo_gate_message(&held);
    if ready.is_empty() {
        let conditions = io::set_ready(
            &existing,
            generation,
            io::ReadyOutcome::Reconciling,
            held.ready_reason(),
            &gate_message,
        );
        let conditions = io::upsert_gate(
            &conditions,
            &kopiur_api::gates::POLICY_REPOSITORY_NOT_READY_GATE,
            &gate_message,
            generation,
        );
        io::patch_status_if_changed(
            &api,
            &name,
            current.as_ref(),
            serde_json::json!({ "observedGeneration": generation, "conditions": conditions }),
        )
        .await?;
        return Ok(Action::requeue(std::time::Duration::from_secs(15)));
    }
    // The normalized repo keys the ready subset covers — the execution filter
    // for repo-touching work (prunes) while part of the fleet is down.
    let ready_keys: std::collections::BTreeSet<String> = ready
        .iter()
        .map(|t| kopiur_api::common::repo_key(&t.rref, &namespace))
        .collect();

    // §3: surface the most recent successful child Snapshot timestamp (backs the
    // LAST-SNAPSHOT column + the staleness alert). Deterministic (the max endTime
    // over this policy's Succeeded Snapshots), so an unchanged value is a no-op
    // patch. Computed from the `backups` slice fetched once above (#382 M1 —
    // this was a second, byte-identical CONFIG_LABEL LIST).
    let last_successful = latest_successful_end_time(&backups);
    // Does this policy have a verifiable backup yet? Backs the #168 verification gate
    // below (captured before `last_successful` is consumed by the status patch).
    let has_successful_snapshot = last_successful.is_some();

    // 2. Enforce GFS retention over this policy's Snapshots (the Snapshot finalizer
    //    governs the kopia snapshot itself). The LIST happens above the
    //    repository-readiness gate — only the prune is conditional. `retention: None`
    //    deliberately means "never prune" (see `validate::snapshot`).
    // Bound the `Unchanged` rows FIRST and unconditionally: they accumulate
    // whether or not `spec.retention` is configured, because GFS never sees
    // them (no manifest, so no retention view). `retention: None` means "never
    // prune real restore points" — it does not mean "hoard empty ones".
    // Single→multi edit convergence (#368): promote each produced child's
    // run-time repository pin (`status.resolved.repository`) to the mint-time
    // spec pin the multi-repo retention buckets key on. Pure decision
    // ([`repository_pin_backfill_patches`]), SSA execution under a dedicated
    // field manager, bounded batch, idempotent — a no-op for every already-
    // pinned (or pin-less) row, so steady state issues zero writes.
    if is_multi {
        for (cr_name, body) in repository_pin_backfill_patches(&backups) {
            backfill_spec_repository_pin(&backup_api, &cr_name, body).await?;
            tracing::info!(config = %name, backup = %cr_name, "backfilled spec.repository pin from status.resolved (single→multi edit)");
        }
    }

    let unchanged_prunes = executable_prunes(
        unchanged_snapshots_to_prune(
            &backups,
            kopiur_api::consts::effective_failed_jobs_history_limit(None),
            is_multi,
        ),
        &backups,
        &ready_keys,
        all_ready,
    );
    for cr_name in unchanged_prunes {
        // #382 C2: the selection may be store-derived — trust the cache to
        // SELECT, verify live before DESTROYING. Gone/terminating rows skip.
        if !io::confirm_row_live(&backup_api, &cr_name).await? {
            continue;
        }
        // Stamp `pruned-by` THEN delete, exactly like every other operator
        // prune, so the finalizer classifies it as ours and the mass-deletion
        // breaker stays out of the way.
        io::annotate_then_delete_snapshot(&backup_api, &cr_name, PrunedBy::FailedHistory).await?;
        tracing::info!(config = %name, backup = %cr_name, "pruned Unchanged Snapshot (history limit)");
    }

    // Failed MANUAL runs: no schedule bounds them, so the policy does, by the
    // flat default (#695). Same execution idiom as the `Unchanged` bound above.
    let manual_failed_prunes = executable_prunes(
        manual_failed_snapshots_to_prune(
            &backups,
            kopiur_api::consts::effective_failed_jobs_history_limit(None),
        ),
        &backups,
        &ready_keys,
        all_ready,
    );
    for cr_name in manual_failed_prunes {
        if !io::confirm_row_live(&backup_api, &cr_name).await? {
            continue;
        }
        io::annotate_then_delete_snapshot(&backup_api, &cr_name, PrunedBy::FailedHistory).await?;
        tracing::info!(config = %name, backup = %cr_name, "pruned failed manual Snapshot (failedJobsHistoryLimit default)");
    }

    if let Some(retention) = config.spec.retention.as_ref() {
        let selected = backups_to_delete(&backups, retention, is_multi);
        // Split the selected set: normal (live) prunes get stamp-then-delete;
        // an ALREADY-terminating selected CR that lacks a valid pruned-by
        // annotation (an old-operator prune straddling this upgrade) is
        // reclassified by stamping the annotation only, so its finalizer drains
        // as a prune rather than being held as an external mass deletion.
        let (to_delete, to_stamp_only) = partition_retention_prune(&backups, &selected);
        // Execute deletes only against the READY repo subset (#368 M10): a
        // delete fires the Snapshot finalizer, which contacts the row's
        // repository — against a down repo that parks the row in `Deleting`
        // for nothing. Deferred rows are re-selected next pass. `to_stamp_only`
        // is NOT filtered: a stamp is a pure annotation write (the row is
        // already terminating), and deferring it would hold the very
        // reclassification that keeps breaker-held drains moving.
        let to_delete = executable_prunes(to_delete, &backups, &ready_keys, all_ready);
        for cr_name in &to_delete {
            // #382 C2: live-verify each store-selected row before destruction —
            // a row that vanished (or started terminating) since the reflector
            // snapshot must not be re-deleted.
            if !io::confirm_row_live(&backup_api, cr_name).await? {
                continue;
            }
            // Stamp `pruned-by: retention` THEN delete, so the finalizer bypasses
            // the mass-deletion breaker + cascade guard (this is an operator prune,
            // never an external deletion). 404-tolerant + idempotent internally.
            io::annotate_then_delete_snapshot(&backup_api, cr_name, PrunedBy::Retention).await?;
            tracing::info!(config = %name, backup = %cr_name, "pruned backup (GFS retention)");
        }
        for cr_name in &to_stamp_only {
            io::stamp_pruned_by(&backup_api, cr_name, PrunedBy::Retention).await?;
            tracing::info!(config = %name, backup = %cr_name, "marked a Snapshot already being deleted as a retention prune");
        }
        // `active` = live snapshots that survive GFS (all selected are being
        // removed one way or another, so subtract the full selected set — the
        // same count the pre-partition code reported).
        let active = backups.len().saturating_sub(selected.len());
        // Only stamp `lastPruneAt`/`lastPruneDeleted` when a prune actually
        // happened. Writing `now()` on every reconcile made the status differ each
        // pass → resourceVersion bump → watch event → self-triggered reconcile (the
        // same hot-loop class as the repo bug). Between prunes the PRIOR values are
        // carried forward (a JSON merge would preserve them anyway), so the desired
        // object compares equal to the stored one and the guarded write is skipped.
        //
        // Built from the CRD's own `RetentionSummary` so the field names cannot
        // drift from the structural schema: this used to write the pre-rename
        // `activeBackupCount`, which the apiserver SILENTLY PRUNED (the schema
        // field is `activeSnapshotCount`) — caught by the retention e2e.
        let pruned = !to_delete.is_empty();
        let prior = config.status.as_ref().and_then(|s| s.retention.as_ref());
        let summary = kopiur_api::snapshot_policy::RetentionSummary {
            active_snapshot_count: Some(active as i64),
            last_prune_at: if pruned {
                Some(Utc::now().to_rfc3339())
            } else {
                prior.and_then(|r| r.last_prune_at.clone())
            },
            last_prune_deleted: if pruned {
                Some(to_delete.len() as i64)
            } else {
                prior.and_then(|r| r.last_prune_deleted)
            },
        };
        io::patch_status_if_changed(
            &api,
            &name,
            current.as_ref(),
            serde_json::json!({ "retention": summary }),
        )
        .await?;
    }

    // §5 (M6): auto-adopt discovered snapshots whose resolved identity matches
    // this recipe. Runs AFTER the retention block (inv. 6) and consumes a
    // SEPARATE cluster-wide LIST — the retention pass above already acted on the
    // `backups` LIST taken before adoption, so one reconcile never both adopts
    // and prunes the same rows (the newly-adopted rows are first seen by the
    // NEXT pass's retention). `Some(requeue)` after a wave / scan request.
    let adoption_requeue = run_adoption(
        ctx,
        &api,
        config,
        &namespace,
        &name,
        &ready,
        is_multi,
        &backups,
        current.as_ref(),
    )
    .await?;

    // #368 M10: fold the verify movers' entry-keyed stamps into the per-repo
    // `status.verification` Vec (multi only; the controller is the vec's single
    // writer — see `verification::fold_verification`). `None` for the classic
    // single-repo shape, whose flat `lastVerified` the mover stamps directly.
    // #456: the verification member grid. ONE `match_pvcs` LIST per RECONCILE
    // (never per repository — `verify_step` runs once per repository and would
    // otherwise multiply it by the repository count), and only for a policy
    // that actually configures verification. A `pvcSelector` policy fans out to
    // one cell per matched PVC, each verifying its OWN kopia source path; every
    // other shape yields exactly one member with no member dimension.
    let verify_members = match config.spec.verification.is_some() {
        true => crate::verification::resolve_verify_members(ctx, config).await?,
        false => Vec::new(),
    };
    if config.spec.verification.is_some() && verify_members.is_empty() {
        tracing::warn!(
            policy = %name,
            "verification is set but the pvcSelector matched no PersistentVolumeClaim, so \
             nothing is verified. Fix: check the selector's labels."
        );
    }
    let folded =
        fold_multi_verification(config, is_multi, &repo_targets, &verify_members, &namespace);

    // Final status: Ready when every repository is (Reconciling + the
    // registered `RepositoriesReady` gate otherwise), the observedGeneration,
    // the §3 lastSuccessfulSnapshot, the `repositorySummary` print column, and
    // the folded per-repo verification state.
    let conditions = policy_ready_conditions(
        &existing,
        generation,
        all_ready,
        held.ready_reason(),
        &gate_message,
    );
    // Warn-only: surface a deep-verify scratch `storageClassName` that is a silent
    // no-op (set with no effective `capacity` → an `emptyDir`, which has no
    // StorageClass). Folded into the SAME status patch as set_ready (single writer,
    // no two-writer flip-flop) and upserted in place so it self-clears (True→False)
    // when a capacity is added. The Warning Event fires only on the flip to True, so
    // a steady Ignored state doesn't re-publish every reconcile. Evaluated over
    // every READY repository for the multi-repo shape (any repo whose merged
    // scratch config is a no-op flags it).
    let conditions = match select_scratch_state(config, &ready) {
        Some(state) => {
            let was_ignored = existing
                .iter()
                .find(|c| c.type_ == crate::consts::SCRATCH_STORAGE_CLASS_IGNORED_CONDITION)
                .is_some_and(|c| c.status == "True");
            if state.ignored && !was_ignored {
                io::publish_warning_event(
                    ctx,
                    config,
                    crate::consts::SCRATCH_STORAGE_CLASS_IGNORED_REASON,
                    crate::consts::SET_SCRATCH_CAPACITY_ACTION,
                    &state.message,
                )
                .await;
            }
            io::upsert_condition(
                &conditions,
                crate::consts::SCRATCH_STORAGE_CLASS_IGNORED_CONDITION,
                state.ignored,
                if state.ignored {
                    crate::consts::SCRATCH_STORAGE_CLASS_IGNORED_REASON
                } else {
                    crate::consts::SCRATCH_STORAGE_CLASS_HONORED_REASON
                },
                &state.message,
                generation,
            )
        }
        None => conditions,
    };
    let conditions = kopia_args_conditions(ctx, config, conditions, &existing, generation).await;
    let status = final_status_body(
        config,
        generation,
        conditions,
        last_successful.as_deref(),
        &repo_targets,
        &folded,
    )?;
    io::patch_status_if_changed(&api, &name, current.as_ref(), status).await?;

    // §4: surface the most recent successful verify as a gauge for staleness
    // alerting (mirrors kopiur_snapshot_last_success_timestamp_seconds). The mover
    // stamps `status.lastVerified` on a successful quick/deep verify (single-repo);
    // for multi the folded MIN across current repos is the honest fleet-wide age.
    // No-op until a first verify lands.
    // `Flat` reads the value the mover stamped directly; `Undecided` made no
    // decision, so the gauge keeps reporting the last real verification and
    // AGES — which is exactly what staleness alerting fires on. Clearing it
    // instead would delete the series and make "nothing is being verified"
    // unalertable (review S1).
    let flat_verified = match &folded {
        VerifyFold::Grid(f) => f.folded.flat.clone(),
        VerifyFold::Flat | VerifyFold::Undecided => {
            config.status.as_ref().and_then(|s| s.last_verified.clone())
        }
    };
    if let Some(ts) = flat_verified.as_deref().and_then(rfc3339_unix_secs) {
        ctx.metrics.set_snapshot_verified(&namespace, &name, ts);
    }

    // §4: first-class verification scheduling. When `spec.verification` is set, the
    // policy reconciler doubles as the verify scheduler (mirroring the Maintenance
    // kernel): it spawns per-slot quick/deep verify Jobs and tracks them — one per
    // READY repository for the multi-repo shape (#368 M10), each anchored on ITS
    // OWN per-repo lastVerified. When absent, `verify_step` is a no-op (None) and
    // the steady 300s requeue applies. Otherwise requeue on the shorter of the
    // steady cadence and the verify cadence so a due verification fires on time.
    let steady = std::time::Duration::from_secs(300);
    let verify_requeue = run_verify_steps(
        config,
        ctx,
        &namespace,
        &VerifySteps {
            ready: &ready,
            folded: folded.grid(),
            members: &verify_members,
            backups: &backups,
            has_successful_snapshot,
        },
    )
    .await?;
    let base = match verify_requeue {
        Some(verify_requeue) => steady.min(verify_requeue),
        None => steady,
    };
    // A not-ready subset keeps the prompt readiness-poll cadence so recovery is
    // observed quickly (same 15s the all-parked path uses).
    let base = if all_ready {
        base
    } else {
        base.min(std::time::Duration::from_secs(15))
    };
    // A fresh adoption wave / scan request pulls the next reconcile in sooner
    // (belt — the policy/repository watches usually re-trigger before this).
    let requeue = match adoption_requeue {
        Some(a) => base.min(a),
        None => base,
    };
    Ok(Action::requeue(requeue))
}

/// What this reconcile is entitled to SAY about verification status.
///
/// The three arms were ONE `Option` before, and collapsing the middle one into
/// `None` was a data-integrity bug with two faces (review F2 + S1): a
/// `pvcSelector` that matched nothing produced no members, which read as "this
/// policy has no member dimension", so [`final_status_body`] nulled
/// `verificationStamps` WHOLESALE while never naming `lastVerified` — and
/// RFC 7386 treats an omitted key as a no-op. The claim survived; the evidence
/// under it did not. One relabelled app, or one reconcile of watch lag, and
/// every member's stamp was gone: `verify_cell_anchor` then found nothing,
/// `tier_after(None)` anchored a year in the past, `due_tier` preferred DEEP
/// for EVERY member, and a 4-PVC policy at `deep.capacity: 500Gi` ran four
/// sequential full scratch restores for volumes verified yesterday.
enum VerifyFold {
    /// No verification grid: one repository, and no member dimension. The
    /// mover stamps the flat `status.lastVerified` directly and the multi-only
    /// surfaces can be retired (a multi→single spec edit).
    Flat,
    /// `spec.verification` IS configured and the policy's `pvcSelector`
    /// matched NO `PersistentVolumeClaim`: the reconcile has no verification
    /// observation to fold and **makes no verification status decision at
    /// all** — no `lastVerified`, no `verification`, no stamp prune.
    ///
    /// The residual error is deliberate and is the safe one: a member that was
    /// genuinely removed keeps an inert stamp until the selector matches
    /// something again, at which point `stamp_key_live` prunes it as usual. An
    /// orphan stamp can never make a missing member look verified — the fold
    /// only ever LOOKS UP the keys of CURRENT members, so an extra key is read
    /// by nobody — whereas deleting a live one costs hours of backend egress
    /// and erases the `kopiur_snapshot_verified` series that staleness
    /// alerting fires on. A frozen `lastVerified` also keeps AGEING, so it
    /// trips that same alert; a cleared one is silent. Nothing is quietly
    /// claimed here either: the caller logs a `WARN` naming the selector.
    Undecided,
    /// The (repository x member) grid: a repository dimension, a member
    /// dimension, or both.
    Grid(MultiVerification),
}

impl VerifyFold {
    /// The grid, when this pass has one. [`VerifyFold::Undecided`] is
    /// deliberately NOT a grid: every consumer that folds or prunes must see
    /// "no decision", not "an empty grid".
    fn grid(&self) -> Option<&MultiVerification> {
        match self {
            VerifyFold::Grid(mv) => Some(mv),
            VerifyFold::Flat | VerifyFold::Undecided => None,
        }
    }
}

/// The entry-keyed verification fold inputs + result: the CURRENT stamp grid
/// (repositories x members) and the folded state. Extracted so
/// `reconcile_inner` only gains a call (complexity ratchet).
struct MultiVerification {
    /// `(normalized ref, stamp-key repository segment)` per current repo, spec
    /// order. A single-repository policy carries exactly one pair whose segment
    /// is the EMPTY string — the repo-agnostic segment its `#<member_tag>` stamp
    /// keys use.
    current_repos: Vec<(RepositoryRef, String)>,
    /// The current member tags (#456), empty when the policy does not fan out.
    members: Vec<String>,
    /// Whether to publish the per-repo `status.verification` Vec. `true` only
    /// for a genuinely multi-repository policy: a single-repo fan-out has no
    /// per-repository dimension to surface, and inventing a one-entry Vec for
    /// it would change a status wire nobody asked to change.
    publish_entries: bool,
    folded: crate::verification::FoldedVerification,
}

/// See [`VerifyFold`] and [`MultiVerification`].
fn fold_multi_verification(
    config: &SnapshotPolicy,
    is_multi: bool,
    repo_targets: &[&RepositoryRef],
    verify_members: &[crate::verification::VerifyMember],
    namespace: &str,
) -> VerifyFold {
    // Configured, but nothing matched: make NO verification status decision
    // this pass. Checked BEFORE everything else because it is invisible
    // downstream — an empty member list is indistinguishable from "no member
    // dimension" in the single-repo branch, and in the multi-repo branch it
    // makes `member_keys` empty so the prune deletes every `#<tag>` stamp
    // there is. `run_verify_steps` already has this guard; `final_status_body`
    // runs FIRST and did not. See [`VerifyFold::Undecided`].
    if config.spec.verification.is_some() && verify_members.is_empty() {
        return VerifyFold::Undecided;
    }
    let members: Vec<String> = verify_members
        .iter()
        .filter_map(|m| m.member_tag.clone())
        .collect();
    // Stamps-map mode: a repository dimension, a member dimension, or both.
    if !is_multi && members.is_empty() {
        return VerifyFold::Flat;
    }
    let current_repos: Vec<(RepositoryRef, String)> = match is_multi {
        true => repo_targets
            .iter()
            .map(|r| {
                (
                    kopiur_api::common::normalized_repository_ref(r, namespace),
                    kopiur_api::common::repo_key(r, namespace),
                )
            })
            .collect(),
        false => repo_targets
            .iter()
            .take(1)
            .map(|r| {
                (
                    kopiur_api::common::normalized_repository_ref(r, namespace),
                    String::new(),
                )
            })
            .collect(),
    };
    if current_repos.is_empty() {
        return VerifyFold::Flat;
    }
    let existing_entries = config
        .status
        .as_ref()
        .map(|s| s.verification.clone())
        .unwrap_or_default();
    let stamps = config
        .status
        .as_ref()
        .map(|s| s.verification_stamps.clone())
        .unwrap_or_default();
    let folded = crate::verification::fold_verification(
        &current_repos,
        &existing_entries,
        &stamps,
        &members,
        namespace,
    );
    VerifyFold::Grid(MultiVerification {
        current_repos,
        members,
        publish_entries: is_multi,
        folded,
    })
}

/// **Pure.** The kstatus conditions for the final policy status write: Ready
/// when every repository is, Reconciling (reason `RepositoryNotReady`) plus the
/// BLOCKED `RepositoriesReady` gate otherwise. On the all-ready side the gate
/// is cleared to `True` only when the condition already exists — a policy that
/// was never gated never grows the condition, keeping the healthy single-repo
/// status wire byte-identical.
fn policy_ready_conditions(
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
    generation: Option<i64>,
    all_ready: bool,
    held_reason: &str,
    gate_message: &str,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    if all_ready {
        let conditions = io::set_ready(
            existing,
            generation,
            io::ReadyOutcome::Ready,
            "Reconciled",
            "SnapshotPolicy reconciled; retention enforced",
        );
        if existing
            .iter()
            .any(|c| c.type_ == crate::consts::REPOSITORIES_READY_CONDITION)
        {
            io::upsert_condition(
                &conditions,
                crate::consts::REPOSITORIES_READY_CONDITION,
                true,
                "AllRepositoriesReady",
                "every referenced repository is Ready",
                generation,
            )
        } else {
            conditions
        }
    } else {
        let conditions = io::set_ready(
            existing,
            generation,
            io::ReadyOutcome::Reconciling,
            held_reason,
            gate_message,
        );
        io::upsert_gate(
            &conditions,
            &kopiur_api::gates::POLICY_REPOSITORY_NOT_READY_GATE,
            gate_message,
            generation,
        )
    }
}

/// **Pure.** The `UnsupportedKopiaArgs` state for a policy (#708): `Some((true,
/// message))` when its legacy `spec.extraArgs` carries refused kopia flags,
/// `Some((false, …))` to clear a condition that is present, `None` when there is
/// nothing to say (no findings and never flagged) — so a healthy policy's status
/// never grows the condition.
fn kopia_args_state(
    spec: &kopiur_api::SnapshotPolicySpec,
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Option<(bool, String)> {
    let findings = kopiur_api::validate::legacy_extra_args_findings(spec);
    if findings.is_empty() {
        return existing
            .iter()
            .any(|c| c.type_ == crate::consts::UNSUPPORTED_KOPIA_ARGS_CONDITION)
            .then(|| {
                (
                    false,
                    "spec.extraArgs carries no refused kopia flag".to_string(),
                )
            });
    }
    let detail: Vec<String> = findings.into_iter().map(|f| f.message).collect();
    Some((
        true,
        format!(
            "spec.extraArgs carries kopia flags Kopiur refuses; backups still pass them \
             unchanged, but the next edit of spec.extraArgs is refused until they are \
             removed: {}",
            detail.join("; ")
        ),
    ))
}

/// Fold [`kopia_args_state`] into the status conditions, with a Warning Event
/// on the flip to `True` only (a steady state does not re-publish).
async fn kopia_args_conditions(
    ctx: &Context,
    config: &SnapshotPolicy,
    conditions: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition>,
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
    generation: Option<i64>,
) -> Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition> {
    let Some((refused, message)) = kopia_args_state(&config.spec, existing) else {
        return conditions;
    };
    let was_refused = existing
        .iter()
        .any(|c| c.type_ == crate::consts::UNSUPPORTED_KOPIA_ARGS_CONDITION && c.status == "True");
    if refused && !was_refused {
        io::publish_warning_event(
            ctx,
            config,
            crate::consts::UNSUPPORTED_KOPIA_ARGS_REASON,
            crate::consts::FIX_EXTRA_ARGS_ACTION,
            &message,
        )
        .await;
    }
    io::upsert_condition(
        &conditions,
        crate::consts::UNSUPPORTED_KOPIA_ARGS_CONDITION,
        refused,
        if refused {
            crate::consts::UNSUPPORTED_KOPIA_ARGS_REASON
        } else {
            crate::consts::KOPIA_ARGS_SUPPORTED_REASON
        },
        &message,
        generation,
    )
}

/// **Pure-ish** (no IO): the deep-verify scratch no-op state to surface, over
/// every READY target — any repo whose MERGED scratch config ignores its
/// storageClass flags the policy; else the first evaluable state so the
/// condition self-clears.
fn select_scratch_state(
    config: &SnapshotPolicy,
    ready: &[&PolicyRepoTarget],
) -> Option<crate::verification::ScratchStorageClassState> {
    let v = config.spec.verification.as_ref()?;
    let mut first = None;
    for t in ready {
        match crate::verification::scratch_storage_class_state(&t.repo, v) {
            Some(st) if st.ignored => return Some(st),
            Some(st) if first.is_none() => first = Some(st),
            Some(_) | None => {}
        }
    }
    first
}

/// Build the final guarded status body: observedGeneration + conditions +
/// `lastSuccessfulSnapshot` (only when known — never thrashed with null) +
/// `repositorySummary` + the folded multi-repo verification state.
///
/// Multi-repo verification writes: the folded `verification` Vec, the flat
/// `lastVerified` (the fold's MIN — explicit `null` ONCE when it regresses to
/// unknown while a prior value exists, e.g. a just-added unverified repo),
/// and per-key `null`s pruning `verificationStamps` entries for repositories
/// no longer in the spec. A single-repo policy that previously was multi gets
/// its multi-only surfaces (`verification`, `verificationStamps`) nulled once.
/// Every conditional is keyed off the PRIOR status so the steady-state body
/// compares equal and the guarded write stays a no-op.
///
/// [`VerifyFold::Undecided`] names none of those keys: a merge patch that does
/// not mention a key leaves it exactly as it was, which is the whole point —
/// see that variant for why preserving a possibly-orphaned stamp is the safe
/// error and deleting a live one is not.
fn final_status_body(
    config: &SnapshotPolicy,
    generation: Option<i64>,
    conditions: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition>,
    last_successful: Option<&str>,
    repo_targets: &[&RepositoryRef],
    folded: &VerifyFold,
) -> Result<serde_json::Value> {
    let names: Vec<&str> = repo_targets.iter().map(|r| r.name.as_str()).collect();
    let mut status = serde_json::json!({
        "observedGeneration": generation,
        "conditions": conditions,
        "repositorySummary": repository_summary_string(&names),
    });
    if let Some(ts) = last_successful {
        status["lastSuccessfulSnapshot"] = serde_json::json!(ts);
    }
    let prior = config.status.as_ref();
    match folded {
        VerifyFold::Grid(mv) => {
            if mv.publish_entries {
                status["verification"] = serde_json::to_value(&mv.folded.entries)?;
            } else if prior.is_some_and(|s| !s.verification.is_empty()) {
                // multi -> single-repo-with-fan-out edit: the per-repo Vec has
                // no meaning here, and would otherwise linger forever.
                status["verification"] = serde_json::Value::Null;
            }
            let prior_flat = prior.is_some_and(|s| s.last_verified.is_some());
            match (&mv.folded.flat, prior_flat) {
                (Some(ts), _) => status["lastVerified"] = serde_json::json!(ts),
                // Regressed to unknown while a prior value exists: clear it
                // once, then stay silent. This is also what clears the #456
                // false-pass timestamp on a selector policy's FIRST fan-out
                // reconcile — the pre-fix flat `lastVerified` was stamped by a
                // pathless quick verify that matched zero manifests and exited
                // 0, so it is not proof of anything and must not anchor the
                // catch-up.
                (None, true) => status["lastVerified"] = serde_json::Value::Null,
                (None, false) => {}
            }
            let repo_keys: std::collections::BTreeSet<&str> =
                mv.current_repos.iter().map(|(_, k)| k.as_str()).collect();
            let member_keys: std::collections::BTreeSet<&str> =
                mv.members.iter().map(String::as_str).collect();
            let stale: serde_json::Map<String, serde_json::Value> = prior
                .map(|s| {
                    s.verification_stamps
                        .keys()
                        .filter(|k| {
                            !crate::verification::stamp_key_live(k, &repo_keys, &member_keys)
                        })
                        .map(|k| (k.clone(), serde_json::Value::Null))
                        .collect()
                })
                .unwrap_or_default();
            if !stale.is_empty() {
                status["verificationStamps"] = serde_json::Value::Object(stale);
            }
        }
        VerifyFold::Flat => {
            // multi→single edit: the multi-only surfaces would otherwise
            // linger forever. Null them exactly once (conditional on the prior
            // status actually carrying them).
            if prior.is_some_and(|s| !s.verification.is_empty()) {
                status["verification"] = serde_json::Value::Null;
            }
            if prior.is_some_and(|s| !s.verification_stamps.is_empty()) {
                status["verificationStamps"] = serde_json::Value::Null;
            }
        }
        // Name NOTHING verification-related. This pass observed no cell, so it
        // has nothing to say. Falling into the `Flat` arm instead — which is
        // what an empty member set used to do — deleted a working policy's
        // whole stamp map on a one-reconcile selector blip (S1) while leaving
        // its `lastVerified` claim standing over the hole (F2).
        VerifyFold::Undecided => {}
    }
    Ok(status)
}

/// **Pure.** One (repository x member) verify cell's last-verified anchor.
///
/// * a fan-out member anchors on ITS OWN stamp, so member B's recent verify
///   never defers member A's due slot (the same per-repository reasoning #368
///   applied one dimension up);
/// * a multi-repo, single-member cell anchors on its folded per-repo entry;
/// * the classic single-repo single-member cell anchors on the flat
///   `status.lastVerified` — byte-identical behavior.
fn verify_cell_anchor(
    config: &SnapshotPolicy,
    folded: Option<&MultiVerification>,
    stamps: &std::collections::BTreeMap<String, String>,
    stamp_key: Option<&str>,
    is_fanout: bool,
    repo_key: Option<&str>,
    namespace: &str,
) -> Option<DateTime<Utc>> {
    let parse_ts = |s: &str| {
        DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.with_timezone(&Utc))
    };
    if is_fanout {
        return stamp_key
            .and_then(|k| stamps.get(k))
            .map(String::as_str)
            .and_then(parse_ts);
    }
    match (folded, repo_key) {
        (Some(mv), Some(key)) => mv
            .folded
            .entries
            .iter()
            .find(|e| kopiur_api::common::repo_key(&e.repository, namespace) == key)
            .and_then(|e| e.last_verified.as_deref())
            .and_then(parse_ts),
        _ => config
            .status
            .as_ref()
            .and_then(|s| s.last_verified.as_deref())
            .and_then(parse_ts),
    }
}

/// The verification scheduling loop over the (READY repository x member) grid
/// (thin orchestration over [`crate::verification::verify_step`]).
///
/// The classic shape — a single repository and a single member — runs exactly
/// one step with the flat `lastVerified` anchor (byte-identical behavior). A
/// multi-repo policy adds a repository dimension (#368) and a `pvcSelector`
/// policy adds a member dimension (#456); both together are the full grid.
///
/// Two hoists, both because this function runs ONCE per reconcile while
/// `verify_step` runs once per cell: `match_pvcs` (the caller's
/// `verify_members`) and the #168 discovered-snapshot probe (per repository —
/// it is a per-repository fact).
///
/// Concurrency: quick members of one repository run CONCURRENTLY (independent
/// short reads), while deep members run SEQUENTIALLY (`deep_hold`) — each deep
/// member provisions its own `deep.capacity` of scratch, so a 4-PVC policy at
/// `500Gi` would otherwise ask for 2 TiB of ephemeral storage at once.
///
/// Returns the minimum requested requeue.
struct VerifySteps<'a> {
    /// The READY repository targets, in spec order.
    ready: &'a [&'a PolicyRepoTarget],
    /// The entry-keyed fold, `None` for the classic flat shape.
    folded: Option<&'a MultiVerification>,
    /// The verification members (#456) — one per matched PVC for a selector
    /// policy, exactly one otherwise, EMPTY when a selector matched nothing.
    members: &'a [crate::verification::VerifyMember],
    /// This policy's child Snapshots (the #168 gate's per-repository input).
    backups: &'a [Snapshot],
    /// Whether this policy has any successful backup (the single-repo #168 input).
    has_successful_snapshot: bool,
}

/// The per-repository inputs [`verify_verify_cells`] needs, grouped so its
/// signature stays readable.
struct VerifyCellInputs<'a> {
    /// This policy's child Snapshots (the per-member success input).
    backups: &'a [Snapshot],
    /// `Some(normalized repo key)` for a multi-repository policy.
    repo_key: Option<&'a str>,
    /// Whether this repository holds ANY successful backup from the policy —
    /// the input a path-less (non-selector) member keeps using.
    repo_has_successful: bool,
}

/// One `(has_successful, identity key)` pair per verification member, under ONE
/// repository. Fallible: the identity resolves through
/// [`config_identity_for_path`], so an unresolvable CEL expression parks the
/// policy here rather than silently gating it forever (a gated cell never
/// reaches the work-spec build that would otherwise surface it).
///
/// **The `source_path` argument is load-bearing.** It must be the MEMBER's own
/// derived path, not `None`: the identity key is compared against what the
/// catalog recorded for a discovered/replicated row, and the catalog records
/// the per-member path. Passing `None` here would resolve a different address
/// for every selector member, the #168 escape hatch would never match, and it
/// would be silently dead forever (fail-closed, so nothing would notice).
/// Guarded by `verification::tests::the_member_path_is_what_makes_the_discovered_unlock_match`.
fn verify_verify_cells(
    config: &SnapshotPolicy,
    namespace: &str,
    target: &PolicyRepoTarget,
    verify_members: &[crate::verification::VerifyMember],
    inputs: VerifyCellInputs<'_>,
) -> Result<Vec<(bool, crate::verification::IdentityKey)>> {
    verify_members
        .iter()
        .map(|m| {
            let has_successful = match m.source_path.as_deref() {
                Some(path) => member_has_success(config, inputs.backups, inputs.repo_key, path),
                None => inputs.repo_has_successful,
            };
            let identity = config_identity_for_path(
                config,
                namespace,
                target.repo.identity_defaults.as_ref(),
                m.source_path.as_deref(),
            )?;
            Ok((has_successful, crate::verification::identity_key(&identity)))
        })
        .collect()
}

/// See [`VerifySteps`].
async fn run_verify_steps(
    config: &SnapshotPolicy,
    ctx: &Context,
    namespace: &str,
    steps: &VerifySteps<'_>,
) -> Result<Option<std::time::Duration>> {
    let VerifySteps {
        ready,
        folded,
        members: verify_members,
        backups,
        has_successful_snapshot,
    } = *steps;
    if config.spec.verification.is_none() {
        return Ok(None);
    }
    // A `pvcSelector` that matched nothing: spawn nothing, stamp nothing (the
    // caller warned). Mirrors `SlotMintPlan::NothingMatched` on the backup side
    // — emphatically NOT a pathless run, which is what #456 was.
    if verify_members.is_empty() {
        return Ok(None);
    }
    let is_multi = kopiur_api::is_multi_repo(&config.spec);
    let stamps = config
        .status
        .as_ref()
        .map(|s| s.verification_stamps.clone())
        .unwrap_or_default();
    let mut min_requeue: Option<std::time::Duration> = None;
    let mut deep_hold = false;
    for t in ready {
        let repo_key = is_multi.then(|| kopiur_api::common::repo_key(&t.rref, namespace));
        let repo_has_successful = match repo_key.as_deref() {
            Some(key) => multi_repo_has_success(backups, key),
            None => has_successful_snapshot,
        };
        // #456: the #168 gate is per (repository x member). A member has a
        // verifiable snapshot when a Succeeded child of this policy covers ITS
        // path, or when the repository holds a discovered/replicated row AT ITS
        // IDENTITY. A path-less (non-selector) member keeps the per-policy /
        // per-repository success input, byte-identically.
        let cells = verify_verify_cells(
            config,
            namespace,
            t,
            verify_members,
            VerifyCellInputs {
                backups,
                repo_key: repo_key.as_deref(),
                repo_has_successful,
            },
        )?;
        // The identities of this repository's adopted/replicated rows, read ONCE
        // per repository and only for the identities still GATED. Narrowed by
        // identity rather than a bare "this repository holds SOME foreign row":
        // that unlocked a brand-new policy on a SHARED repository (the ordinary
        // shape there) for an identity with no manifest, which, now that a
        // quick verify covering nothing is terminal, meant a FAILED verify Job
        // every slot until its first own backup.
        let discovered = crate::verification::discovered_identity_index(
            ctx,
            &t.repo,
            &crate::verification::probe_identities(&cells),
        )
        .await?;
        for (member, (has_successful, identity)) in verify_members.iter().zip(cells.iter()) {
            let has_successful = *has_successful;
            let has_discovered = discovered.contains(identity);
            let key =
                crate::verification::stamp_key(repo_key.as_deref(), member.member_tag.as_deref());
            let vt = crate::verification::VerifyTarget {
                rref: &t.rref,
                repo: &t.repo,
                repo_key: repo_key.clone(),
                last_verified: verify_cell_anchor(
                    config,
                    folded,
                    &stamps,
                    key.as_deref(),
                    member.member_tag.is_some(),
                    repo_key.as_deref(),
                    namespace,
                ),
                has_successful,
                source_path: member.source_path.as_deref(),
                member_tag: member.member_tag.as_deref(),
            };
            let out = crate::verification::verify_step(
                config,
                ctx,
                &vt,
                namespace,
                has_discovered,
                deep_hold,
            )
            .await?;
            deep_hold |= out.deep_active;
            if let Some(rq) = out.requeue {
                min_requeue = Some(min_requeue.map_or(rq, |c: std::time::Duration| c.min(rq)));
            }
        }
    }
    Ok(min_requeue)
}

/// One (repository, identity-under-that-repository) target of a live
/// `SnapshotPolicy`, resolved by `reconcile_inner` once per reconcile. The
/// unit of identity is the PAIR — a multi-repo policy legitimately resolves N
/// identities, one under each repository's `identityDefaults`.
pub(crate) struct PolicyRepoTarget {
    /// The spec's ref for this repository, as written.
    rref: RepositoryRef,
    /// The resolved repository surface.
    repo: io::ResolvedRepository,
    /// The policy's identity + sources resolved under THIS repository's
    /// `identityDefaults`.
    resolved: kopiur_api::snapshot_policy::ResolvedPolicy,
}

/// Server-side-apply ONLY `spec.repository` onto a child `Snapshot`, under a
/// dedicated field manager. A dedicated manager (not the shared apply manager)
/// is load-bearing: SSA treats an apply as the manager's FULL intent, so
/// applying this one field under the minting manager would shed its ownership
/// of every other spec field. Force is safe — no other manager claims
/// `spec.repository` on a produced child (mint stamps it only on new
/// multi-repo children, under the same value).
async fn backfill_spec_repository_pin(
    api: &Api<Snapshot>,
    cr_name: &str,
    body: serde_json::Value,
) -> Result<()> {
    use kube::api::{Patch, PatchParams};
    let mut patch = body;
    patch["apiVersion"] = serde_json::json!(kopiur_api::consts::API_VERSION);
    patch["kind"] = serde_json::json!("Snapshot");
    patch["metadata"] = serde_json::json!({ "name": cr_name });
    api.patch(
        cr_name,
        &PatchParams::apply("kopiur-repo-pin-backfill").force(),
        &Patch::Apply(&patch),
    )
    .await?;
    Ok(())
}

/// What one target's adoption pass contributed, aggregated by [`run_adoption`].
struct AdoptionOutcome {
    adopted: u64,
    requested_scan: bool,
    skipped_by_retention: u64,
    /// This target's scan-outcome counts (pre-own-id/retention filters), summed
    /// across targets into `status.adoption.lastScanMatched`/`lastScanUnmatched`.
    identity_matched: u32,
    unmatched: u32,
    identity: String,
}

/// Shared, per-pass inputs threaded to each target's adoption pass — one
/// struct so [`adoption_pass_for_target`] stays under the argument lint and a
/// new shared input cannot be threaded to only SOME targets.
struct AdoptionShared<'a> {
    own_ids: &'a std::collections::BTreeSet<String>,
    has_history: bool,
    scan_requested_identity: Option<&'a str>,
    gate: &'a crate::adoption::AdoptionRetentionGate<'a>,
    now: &'a str,
    multi: bool,
}

/// One repository's slice of the adoption pass: gate → candidate LIST → pure
/// plan → execute → scan request + wave observability. `Ok(None)` when this
/// target's gates keep adoption inert (effective policy `Ignore`, or no
/// resolvable identity to match against).
async fn adoption_pass_for_target(
    ctx: &Context,
    config: &SnapshotPolicy,
    namespace: &str,
    name: &str,
    t: &PolicyRepoTarget,
    shared: AdoptionShared<'_>,
) -> Result<Option<AdoptionOutcome>> {
    use kopiur_api::common::{SnapshotAdoption, effective_adoption};

    // 1. Gate: only when the effective adoption policy (policy → repo → default)
    //    is Adopt. An unresolved identity (nothing to match against) is inert.
    if effective_adoption(config.spec.adoption, t.repo.catalog.as_ref()) != SnapshotAdoption::Adopt
    {
        return Ok(None);
    }
    let Some(policy_identity) = t.resolved.identity.as_ref() else {
        return Ok(None);
    };

    // 2. LIST discovered candidates cluster-wide (inv. 1), scoped to THIS repo.
    let repo_uid = t.repo.owner_ref.uid.as_str();
    let candidates = list_adoption_candidates(ctx, repo_uid).await?;
    let repo_cluster = t
        .repo
        .identity_defaults
        .as_ref()
        .and_then(|d| d.cluster.as_deref());

    // 4. Plan (pure).
    let plan = crate::adoption::plan_adoption(
        SnapshotAdoption::Adopt,
        policy_identity,
        repo_cluster,
        candidates,
        &crate::adoption::AdoptionHistory {
            own_snapshot_ids: shared.own_ids,
            has_history: shared.has_history,
            scan_requested_identity: shared.scan_requested_identity,
        },
        shared.gate,
    );

    // 5. Execute adoptions (inv. 4: create → ensure-status → delete discovered).
    let adopted = execute_adoptions(ctx, config, namespace, repo_uid, &t.rref, &plan.adopt).await?;
    let identity_str = kopiur_api::identity_string(policy_identity);

    // Multi-repo: `status.adoption.scanRequestedIdentity` is single-valued, so
    // the once-per-(policy, identity) no-match scan arm cannot keep its
    // guarantee across N per-repo identities (two repos would alternate the
    // stamp and re-request forever). Restrict that arm to the single-repo
    // shape — byte-identical there; adoption-WAVE scan requests (adopted > 0)
    // keep firing for every repo and converge on their own. Per-repo scan
    // bookkeeping rides M10's per-repo status wire.
    let request_scan = if shared.multi {
        !plan.adopt.is_empty()
    } else {
        plan.request_scan
    };

    // 6. On-demand catalog-scan request (stamp + Normal event).
    if request_scan {
        io::request_catalog_scan(&ctx.client, &t.rref, namespace, shared.now).await?;
        io::publish_normal_event(
            ctx,
            config,
            crate::consts::ADOPTION_SCAN_REQUESTED_REASON,
            crate::consts::AWAIT_CATALOG_SCAN_ACTION,
            &format!(
                "requested a catalog scan on repository {} to find snapshots matching identity \
                 {identity_str} for adoption",
                t.rref.name
            ),
        )
        .await;
    }

    // 7. Adoption-wave observability (metric + Normal event).
    if adopted > 0 {
        ctx.metrics.inc_snapshots_adopted(namespace, name, adopted);
        io::publish_normal_event(
            ctx,
            config,
            crate::consts::SNAPSHOTS_ADOPTED_REASON,
            crate::consts::REVIEW_ADOPTION_ACTION,
            &crate::adoption::adoption_event_message(adopted, &identity_str),
        )
        .await;
        tracing::info!(policy = %name, adopted, identity = %identity_str, "auto-adopted discovered snapshots");
    }

    Ok(Some(AdoptionOutcome {
        adopted,
        requested_scan: request_scan,
        skipped_by_retention: plan.skipped_by_retention,
        identity_matched: plan.identity_matched,
        unmatched: plan.unmatched,
        identity: identity_str,
    }))
}

/// Run one auto-adoption pass for a live `SnapshotPolicy` (M6, fixes #210),
/// AFTER the retention block (inv. 6). `reconcile_inner` only gains the call.
///
/// Loops the (repository, per-repo identity) pairs `reconcile_inner` resolved
/// (#368) — the READY subset only, since adopting against a down repository
/// has nothing to match and its discovered rows aren't going anywhere: each
/// repository's discovered rows are matched against the identity resolved
/// under THAT repository's `identityDefaults`. For the single-repo shape this
/// is exactly one iteration — behavior byte-identical to before.
///
/// `policy_is_multi` is the POLICY shape ([`kopiur_api::is_multi_repo`]), not
/// `targets.len() > 1`: a two-repo policy with one repo down still has a
/// single-valued `status.adoption.scanRequestedIdentity` that cannot keep the
/// once-per-identity no-match-scan guarantee, so the multi restriction must
/// not silently lift while the fleet is degraded.
///
/// Returns `Some(requeue)` when this pass adopted rows OR stamped an on-demand
/// catalog-scan request (a belt requeue so the wave settles promptly); `None`
/// means nothing happened — fall through to the normal steady-state return.
///
/// `backups` is the retention pass's `CONFIG_LABEL` child population, reused
/// here to derive this policy's own kopia ids + whether it has any history
/// (never re-enumerated). The discovered candidates come from a SEPARATE
/// install-scope-wide enumeration per repository
/// ([`list_adoption_candidates`] — reflector store when synced, live LIST
/// otherwise, #382 M3).
#[allow(clippy::too_many_arguments)]
async fn run_adoption(
    ctx: &Context,
    api: &Api<SnapshotPolicy>,
    config: &SnapshotPolicy,
    namespace: &str,
    name: &str,
    targets: &[&PolicyRepoTarget],
    policy_is_multi: bool,
    backups: &[Snapshot],
    current: Option<&serde_json::Value>,
) -> Result<Option<std::time::Duration>> {
    // Own kopia ids + history from the retention child LIST (no re-LIST) —
    // shared across targets: kopia snapshot ids are unique per row regardless
    // of which repository holds them.
    let (own_ids, has_history) = own_snapshot_ids_and_history(backups);
    let scan_requested_identity = config
        .status
        .as_ref()
        .and_then(|s| s.adoption.as_ref())
        .and_then(|a| a.scan_requested_identity.as_deref());

    // Retention gate inputs (adoption inv. 8), from the SAME pre-prune `backups`
    // slice the retention pass just evaluated. That pre-prune evaluation matches
    // what the next retention pass will decide because `select_kept` is
    // time-invariant (buckets derive purely from end times), removing a non-kept
    // row never changes any other row's bucket outcome, and equal-end_time ties
    // break by id — with candidate views carrying the future adopted CR name, so
    // gate-time and next-pass tie-breaks are bit-identical. (Multi-repo note:
    // the gate simulates GFS flat over the policy's whole child set — a
    // conservative approximation of the per-(source, repo) buckets; the
    // per-repo gate refinement rides M10's per-repo status wire.)
    let own_views: Vec<SnapshotRetentionView> = backups.iter().filter_map(retention_view).collect();
    let gate = crate::adoption::AdoptionRetentionGate {
        retention: config.spec.retention.as_ref(),
        deletion_policy: crate::adoption::effective_deletion_policy(config),
        own_views: &own_views,
        policy_name: name,
    };

    // A single token for this pass: stamped on the repository AND recorded in
    // `status.adoption` so the two agree.
    let now = Utc::now().to_rfc3339();
    let multi = policy_is_multi;
    let mut outcomes: Vec<AdoptionOutcome> = Vec::new();
    for t in targets.iter().copied() {
        if let Some(outcome) = adoption_pass_for_target(
            ctx,
            config,
            namespace,
            name,
            t,
            AdoptionShared {
                own_ids: &own_ids,
                has_history,
                scan_requested_identity,
                gate: &gate,
                now: &now,
                multi,
            },
        )
        .await?
        {
            outcomes.push(outcome);
        }
    }
    // No target passed the adoption gates (Ignore, or no resolvable identity):
    // nothing ran, nothing to record — preserves the pre-#368 early return.
    if outcomes.is_empty() {
        return Ok(None);
    }
    let adopted = outcomes.iter().map(|o| o.adopted).sum::<u64>();
    let any_scan = outcomes.iter().any(|o| o.requested_scan);
    let identity_str = outcomes
        .iter()
        .rev()
        .find(|o| o.requested_scan)
        .or(outcomes.last())
        .map(|o| o.identity.clone())
        .unwrap_or_default();
    let plan_skipped = outcomes.iter().map(|o| o.skipped_by_retention).sum::<u64>();
    // Scan outcome, summed across the ready targets of THIS pass (a multi-repo
    // policy reports one figure over its whole fleet, per the field contract).
    // Saturating: the counts are inventory, and a wrapped total would be a lie.
    let scan_matched = outcomes
        .iter()
        .fold(0u32, |acc, o| acc.saturating_add(o.identity_matched));
    let scan_unmatched = outcomes
        .iter()
        .fold(0u32, |acc, o| acc.saturating_add(o.unmatched));

    // 7b. Retention-gate observability (adoption inv. 8). Transition-gated: the
    //     event and the status write fire when the withheld COUNT changes, so a
    //     steady fully-withheld state publishes once and then stays byte-silent
    //     (status-churn rule).
    let prior_skipped = u64::from(
        config
            .status
            .as_ref()
            .and_then(|s| s.adoption.as_ref())
            .and_then(|a| a.skipped_by_retention)
            .unwrap_or(0),
    );
    let skipped_changed = plan_skipped != prior_skipped;
    // Same transition gate for the scan counts: they only move when the catalog
    // moves, so a changed count is a real event and cannot self-trigger a
    // reconcile loop (`io::patch_status_if_changed` no-ops an identical patch).
    let prior_adoption = config.status.as_ref().and_then(|s| s.adoption.as_ref());
    let scan_counts_changed = prior_adoption.and_then(|a| a.last_scan_matched)
        != Some(scan_matched)
        || prior_adoption.and_then(|a| a.last_scan_unmatched) != Some(scan_unmatched);
    if plan_skipped > 0 {
        tracing::debug!(
            policy = %name,
            skipped = plan_skipped,
            identity = %identity_str,
            "adoption skipped: retention would prune these snapshots"
        );
        if skipped_changed {
            io::publish_normal_event(
                ctx,
                config,
                crate::consts::ADOPTION_SKIPPED_BY_RETENTION_REASON,
                crate::consts::REVIEW_RETENTION_ACTION,
                &crate::adoption::adoption_skipped_event_message(plan_skipped, &identity_str),
            )
            .await;
        }
    }

    // 8. `status.adoption` summary (guarded, prior-carrying — only touched when
    //    there is activity, so a steady-state pass writes nothing).
    if adopted > 0 || any_scan || skipped_changed || scan_counts_changed {
        write_adoption_status(
            api,
            name,
            current,
            config,
            AdoptionStatusWrite {
                adopted,
                request_scan: any_scan,
                skipped_by_retention: plan_skipped,
                scan_matched,
                scan_unmatched,
                now: &now,
                identity: &identity_str,
            },
        )
        .await?;
        return Ok(Some(std::time::Duration::from_secs(30)));
    }
    Ok(None)
}

/// This repository's discovered rows, install-scope-wide (inv. 1), selected by
/// `origin: discovered` + the repository UID, distilled into
/// [`crate::adoption::AdoptionCandidate`]s.
///
/// Served from the Snapshot reflector store when it is published AND synced
/// (#382 M3 — this was the 7.7MB full-object LIST per repo target per
/// reconcile), else via today's live label-selector LIST (R2: a cold store is
/// never read as "no candidates"). The store covers the same install watch
/// scope as `scoped_api`, and — unlike the namespaced populations — this
/// filter is deliberately NOT namespace-scoped: discovered rows are matched
/// across every namespace the operator watches, exactly like the live LIST.
/// Both label checks (and the terminating/status gates) live in the pure
/// [`crate::adoption::adoption_candidates`], which BORROWS the store rows so
/// full objects are never wholesale-cloned (C8). Every adopt-create is
/// live-verified afterwards ([`execute_adoptions`], C6).
async fn list_adoption_candidates(
    ctx: &Context,
    repo_uid: &str,
) -> Result<Vec<crate::adoption::AdoptionCandidate>> {
    use std::sync::atomic::Ordering;
    let store = ctx.snapshot_store.get();
    if io::read_from_store(store.is_some(), ctx.snapshot_synced.load(Ordering::Acquire))
        && let Some(store) = store
    {
        let rows = store.state();
        return Ok(crate::adoption::adoption_candidates(
            repo_uid,
            rows.iter().map(std::sync::Arc::as_ref),
        ));
    }
    let api: Api<Snapshot> = crate::controllers::scoped_api(&ctx.client, &ctx.watch_scope);
    let lp = ListParams::default().labels(&format!(
        "{}={},{}={repo_uid}",
        crate::consts::ORIGIN_LABEL,
        Origin::Discovered.label_value(),
        crate::consts::REPOSITORY_UID_LABEL,
    ));
    let rows = api.list(&lp).await?.items;
    Ok(crate::adoption::adoption_candidates(repo_uid, &rows))
}

/// **Pure.** From this policy's `CONFIG_LABEL` children: the set of kopia ids
/// they already carry (so an adopted row is never re-adopted), and whether the
/// policy has any HISTORY — a retention-visible (`Succeeded`) row or an already-
/// `Adopted` row. "No history" is what lets a brand-new / recreated policy ask
/// for exactly one on-demand scan.
fn own_snapshot_ids_and_history(
    backups: &[Snapshot],
) -> (std::collections::BTreeSet<String>, bool) {
    let mut ids = std::collections::BTreeSet::new();
    let mut has_history = false;
    for b in backups {
        if let Some(info) = b
            .status
            .as_ref()
            .and_then(|s| s.snapshot.as_ref())
            .filter(|i| !i.kopia_snapshot_id.is_empty())
        {
            ids.insert(info.kopia_snapshot_id.clone());
        }
        // The `Adopted` arm requires the SAME controller-written provenance
        // (`status.snapshot`) as `retention_view` — a forged bare `origin: adopted`
        // label with no status must NOT count as history, or it would suppress a
        // recreated policy's one on-demand scan. (`retention_view` already requires
        // provenance, so a genuine adopted row that has converged to `Succeeded` is
        // caught by the first arm; this arm additionally counts an interim
        // controller-written adopted row before its phase pins.)
        let adopted_with_provenance = crate::snapshot::resolve_origin(b) == Some(Origin::Adopted)
            && b.status
                .as_ref()
                .and_then(|s| s.snapshot.as_ref())
                .is_some();
        if retention_view(b).is_some() || adopted_with_provenance {
            has_history = true;
        }
    }
    (ids, has_history)
}

/// Execute the planned adoptions in order, returning how many succeeded. Each is
/// idempotent and 404/409-tolerant ([`adopt_one`]), so a crash mid-pass re-runs
/// safely next reconcile.
async fn execute_adoptions(
    ctx: &Context,
    config: &SnapshotPolicy,
    namespace: &str,
    repo_uid: &str,
    repo_ref: &RepositoryRef,
    adopt: &[crate::adoption::AdoptionCandidate],
) -> Result<u64> {
    let mut count = 0u64;
    for candidate in adopt {
        // #382 C6: the candidate may come from the reflector store — live-verify
        // the discovered row still exists (and is not mid-finalizer) in ITS OWN
        // namespace before creating the adopted row. A vanished candidate must
        // not become a phantom restore point that later displaces a real one in
        // GFS math; a terminating one is already being expired and must not be
        // re-created under a new identity.
        let discovered_api: Api<Snapshot> =
            Api::namespaced(ctx.client.clone(), &candidate.namespace);
        if !io::confirm_row_live(&discovered_api, &candidate.name).await? {
            continue;
        }
        adopt_one(ctx, config, namespace, repo_uid, repo_ref, candidate).await?;
        count += 1;
    }
    Ok(count)
}

/// **Pure.** Whether the object found at the adopted row's name on a create-409
/// is really THIS candidate's adopted row (a prior wave that crashed before the
/// status patch), and not a name-collision STRANGER. Requires the matching
/// `SNAPSHOT_ID_LABEL` AND a catalog origin label (`adopted`/`discovered`). On a
/// mismatch [`adopt_one`] skips the status patch (and the discovered-row delete)
/// rather than clobber a stranger's status.
fn adopted_row_matches_candidate(existing: &Snapshot, snapshot_id: &str) -> bool {
    let labels = existing.labels();
    let id_matches = labels
        .get(crate::consts::SNAPSHOT_ID_LABEL)
        .map(String::as_str)
        == Some(snapshot_id);
    let origin = labels.get(crate::consts::ORIGIN_LABEL).map(String::as_str);
    let origin_is_catalog = origin == Some(Origin::Adopted.label_value())
        || origin == Some(Origin::Discovered.label_value());
    id_matches && origin_is_catalog
}

/// Adopt one discovered row (inv. 4): CREATE the adopted row FIRST in the
/// POLICY's namespace, ENSURE its status, THEN delete the discovered row in ITS
/// OWN namespace. On create-409 (a prior wave already created it) DO NOT
/// early-return — fall through to re-ensure the status so a crash between create
/// and status-patch is healed, but FIRST verify the occupant is really this
/// candidate's adopted row ([`adopted_row_matches_candidate`]): a name-collision
/// stranger must never have its status overwritten. Every step is 404/409-tolerant.
async fn adopt_one(
    ctx: &Context,
    config: &SnapshotPolicy,
    namespace: &str,
    repo_uid: &str,
    repo_ref: &RepositoryRef,
    candidate: &crate::adoption::AdoptionCandidate,
) -> Result<()> {
    let (adopted, status) =
        crate::adoption::build_adopted_snapshot(config, repo_uid, candidate, repo_ref);
    let cr_name = adopted.name_any();
    let policy_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);

    match policy_api.create(&PostParams::default(), &adopted).await {
        Ok(_) => {}
        // Already exists (a prior wave crashed after create) — verify it is really
        // OUR adopted row before re-ensuring status; do NOT early-return on the
        // happy path.
        Err(kube::Error::Api(ae)) if ae.code == 409 => match policy_api.get_opt(&cr_name).await? {
            Some(existing) if adopted_row_matches_candidate(&existing, &candidate.snapshot_id) => {}
            Some(_) => {
                tracing::warn!(
                    policy = %config.name_any(),
                    adopted = %cr_name,
                    discovered = %candidate.name,
                    "a different Snapshot already uses the adopted name; skipping"
                );
                return Ok(());
            }
            // 409 then vanished (a concurrent delete): nothing to adopt this pass,
            // re-planned on the next reconcile.
            None => return Ok(()),
        },
        Err(e) => return Err(Error::Kube(e)),
    }
    io::patch_status(&policy_api, &cr_name, serde_json::to_value(&status)?).await?;

    // Delete the discovered row in ITS OWN namespace, 404-tolerant.
    let disc_api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), &candidate.namespace);
    match disc_api
        .delete(&candidate.name, &DeleteParams::default())
        .await
    {
        Ok(_) => {}
        Err(kube::Error::Api(ae)) if ae.code == 404 => {}
        Err(e) => return Err(Error::Kube(e)),
    }
    tracing::info!(
        policy = %config.name_any(),
        adopted = %cr_name,
        discovered = %candidate.name,
        "adopted a discovered snapshot"
    );
    Ok(())
}

/// One pass's inputs to [`write_adoption_status`] — one struct so the writer
/// stays under the argument lint and a new recorded fact cannot be threaded to
/// only some call sites.
struct AdoptionStatusWrite<'a> {
    adopted: u64,
    request_scan: bool,
    skipped_by_retention: u64,
    /// Summed over the pass's targets, pre-own-id/retention filters.
    scan_matched: u32,
    scan_unmatched: u32,
    now: &'a str,
    identity: &'a str,
}

/// Merge-patch `status.adoption` with the pass's summary, carrying prior values
/// forward for the fields this pass did not touch so [`io::patch_status_if_changed`]
/// stays a no-op in steady state.
async fn write_adoption_status(
    api: &Api<SnapshotPolicy>,
    name: &str,
    current: Option<&serde_json::Value>,
    config: &SnapshotPolicy,
    pass: AdoptionStatusWrite<'_>,
) -> Result<()> {
    use kopiur_api::snapshot_policy::AdoptionSummary;
    let AdoptionStatusWrite {
        adopted,
        request_scan,
        skipped_by_retention,
        scan_matched,
        scan_unmatched,
        now,
        identity,
    } = pass;
    let prior = config.status.as_ref().and_then(|s| s.adoption.as_ref());
    let prior_total = prior.and_then(|a| a.total_adopted).unwrap_or(0);
    let summary = AdoptionSummary {
        // The CURRENT pass's gate outcome, not prior-carried: this is a live
        // gauge of how many matching rows are deliberately left discovered.
        skipped_by_retention: Some(u32::try_from(skipped_by_retention).unwrap_or(u32::MAX)),
        last_adoption_at: if adopted > 0 {
            Some(now.to_string())
        } else {
            prior.and_then(|a| a.last_adoption_at.clone())
        },
        last_adopted_count: if adopted > 0 {
            Some(adopted as u32)
        } else {
            prior.and_then(|a| a.last_adopted_count)
        },
        total_adopted: Some(prior_total + adopted),
        // Also the CURRENT pass's observation, never prior-carried: a stale
        // count read as live inventory would be worse than none. `0`/`0` is a
        // real answer (empty catalog), which is why it is stamped, not elided.
        last_scan_matched: Some(scan_matched),
        last_scan_unmatched: Some(scan_unmatched),
        scan_requested_at: if request_scan {
            Some(now.to_string())
        } else {
            prior.and_then(|a| a.scan_requested_at.clone())
        },
        scan_requested_identity: if request_scan {
            Some(identity.to_string())
        } else {
            prior.and_then(|a| a.scan_requested_identity.clone())
        },
    };
    io::patch_status_if_changed(
        api,
        name,
        current,
        serde_json::json!({ "adoption": summary }),
    )
    .await?;
    Ok(())
}

/// Pure: the max `status.timing.endTime` over `Succeeded` Snapshots, as RFC3339
/// (backs `status.lastSuccessfulSnapshot`, §3). Fed the per-reconcile `backups`
/// slice — unit-tested without a cluster.
pub fn latest_successful_end_time(backups: &[Snapshot]) -> Option<String> {
    backups
        .iter()
        .filter_map(retention_view)
        .map(|v| v.end_time)
        .max()
        .map(|t| t.to_rfc3339())
}

/// Resolve a `SnapshotPolicy`'s identity into the api `ResolvedIdentity` (reused by
/// the restore reconciler for `fromPolicy` source resolution).
pub fn config_identity(
    config: &SnapshotPolicy,
    namespace: &str,
    defaults: Option<&kopiur_api::IdentityDefaults>,
) -> Result<kopiur_api::common::ResolvedIdentity> {
    // THE shared derivation (#451) — the same call the backup side makes, so a
    // `stream` source resolves `/stream/<fileName>` here instead of the pathless
    // identity the old inline `pvc`/`nfs` derivation produced.
    let source_path = kopiur_api::expand::identity_source_path(config, None)
        .map_err(|e| Error::Validation(e.to_string()))?;
    let inputs = kopiur_api::IdentityInputs {
        object_name: &config.name_any(),
        namespace,
        overrides: config.spec.identity.as_ref(),
        defaults,
        labels: config.metadata.labels.as_ref(),
        annotations: config.metadata.annotations.as_ref(),
        source_path: source_path.as_deref(),
    };
    kopiur_api::resolve_identity(&inputs).map_err(|e| Error::Validation(e.to_string()))
}

/// [`config_identity`] with the kopia source path chosen by the CALLER (#443).
///
/// This is the restore side of a selector policy. `config_identity` derives the
/// path from `sources.first()`, which for a `pvcSelector` policy has no `pvc` at
/// all — so it resolves a PATHLESS identity, whose kopia filter (`user@host:`)
/// matches every member path and takes the newest of them. Restoring one PVC of
/// a multi-PVC policy could therefore fill it with another PVC's data. The
/// restore reconciler derives the right member path with
/// `kopiur_api::expand::restore_source_path` and passes it here.
///
/// The input shape mirrors the BACKUP side (`snapshot::build::resolve_identity_for`)
/// rather than `config_identity`'s: the derived path goes in as
/// `source_path_override` so the identity kernel uses it VERBATIM instead of
/// re-deriving `/pvc/<name>` from a PVC name, which is exactly what the backup
/// did when it wrote the snapshot. `pvc_name`/`default_source_path` still come
/// from the governing source and are inert whenever a path is supplied.
///
/// CEL cannot be affected: the identity context exposes only
/// `namespace`/`policyName`/`labels`/`annotations`/`cluster`, and the path
/// override is applied after both name renders.
///
/// `source_path: None` reproduces [`config_identity`] exactly — including its
/// tolerance of a zero-source legacy policy — except that a policy which HAS
/// sources but derives no path falls back to `/data`, the same fallback the
/// mover identity takes on the backup side, so the two agree on what such a
/// policy was recorded under.
///
/// **Callers MUST pass the derived path for any policy carrying a `pvcSelector`
/// source.** A selector source has no `pvc`, no `nfs` and no override, so
/// `None` there does NOT reproduce `config_identity`'s pathless identity: it
/// takes the `/data` fallback, a path a selector policy was never recorded
/// under (the backup side always passes a per-member fan-out pin), so every
/// lookup misses. Fail closed on
/// [`kopiur_api::expand::restore_source_path`]'s error instead of calling this
/// with `None` — that is the #443 cross-volume guard, and the fan-out driver
/// does exactly that.
pub fn config_identity_for_path(
    config: &SnapshotPolicy,
    namespace: &str,
    defaults: Option<&kopiur_api::IdentityDefaults>,
    source_path: Option<&str>,
) -> Result<kopiur_api::common::ResolvedIdentity> {
    // The caller's derived path wins; without one, fall back to THE shared
    // derivation (#451) — which is exactly what `config_identity` resolves, and
    // which yields `/stream/<fileName>` for a stream source.
    let resolved_path = match source_path {
        Some(p) => Some(p.to_string()),
        None => kopiur_api::expand::identity_source_path(config, None)
            .map_err(|e| Error::Validation(e.to_string()))?,
    };
    let inputs = kopiur_api::IdentityInputs {
        object_name: &config.name_any(),
        namespace,
        overrides: config.spec.identity.as_ref(),
        defaults,
        labels: config.metadata.labels.as_ref(),
        annotations: config.metadata.annotations.as_ref(),
        source_path: resolved_path.as_deref(),
    };
    let mut resolved =
        kopiur_api::resolve_identity(&inputs).map_err(|e| Error::Validation(e.to_string()))?;
    if resolved.source_path.is_none() && !config.spec.sources.is_empty() {
        // Mirrors `resolve_identity_for`'s `/data` fallback: a policy that HAS a
        // source but yields no path was backed up under `/data`, so a restore has
        // to look there. A zero-source legacy policy keeps the pathless
        // identity-only form `config_identity` gives it — turning that into
        // `/data` would break a working restore on upgrade.
        resolved.source_path = Some("/data".to_string());
    }
    Ok(resolved)
}

/// **Pure.** The `status.resolved` mirror body for this pass (#368): the
/// single-repo shape pins its one resolution verbatim (byte-identical wire);
/// the multi shape pins one `repositories` entry per member — the repository
/// as listed plus the identity resolved under ITS `identityDefaults`, which is
/// the admission fork guard's per-repo baseline — and deliberately leaves the
/// top-level `identity` absent (no member is "the" identity).
fn resolved_policy_mirror(
    is_multi: bool,
    targets: &[PolicyRepoTarget],
) -> kopiur_api::snapshot_policy::ResolvedPolicy {
    use kopiur_api::snapshot_policy::{ResolvedPolicy, ResolvedPolicyRepository};
    if !is_multi {
        return targets
            .first()
            .map(|t| t.resolved.clone())
            .unwrap_or_default();
    }
    ResolvedPolicy {
        identity: None,
        // Sources resolve purely from the spec (PVC names / path overrides),
        // identically under every repository — mirrored once.
        sources: targets
            .first()
            .map(|t| t.resolved.sources.clone())
            .unwrap_or_default(),
        repositories: targets
            .iter()
            .map(|t| ResolvedPolicyRepository {
                repository: t.rref.clone(),
                identity: t.resolved.identity.clone(),
            })
            .collect(),
    }
}

/// Resolve the config's identity + per-source paths into a `ResolvedPolicy`
/// status body. Reuses `api::identity::resolve_identity` (tested kernel).
fn resolve_config_identity(
    config: &SnapshotPolicy,
    namespace: &str,
    defaults: Option<&kopiur_api::IdentityDefaults>,
) -> Result<kopiur_api::snapshot_policy::ResolvedPolicy> {
    use kopiur_api::snapshot_policy::{ResolvedPolicy, ResolvedPolicySource};
    // THE shared derivation (#451).
    let source_path = kopiur_api::expand::identity_source_path(config, None)
        .map_err(|e| Error::Validation(e.to_string()))?;
    let inputs = kopiur_api::IdentityInputs {
        object_name: &config.name_any(),
        namespace,
        overrides: config.spec.identity.as_ref(),
        defaults,
        labels: config.metadata.labels.as_ref(),
        annotations: config.metadata.annotations.as_ref(),
        source_path: source_path.as_deref(),
    };
    let identity =
        kopiur_api::resolve_identity(&inputs).map_err(|e| Error::Validation(e.to_string()))?;
    // Per-source `status.resolved.sources[]` rows, also through the shared
    // derivation (#451): the mirror a human reads must show the path kopia
    // actually records, `/stream/<fileName>` included — the old inline
    // `override → /pvc/<name> → nfs.path` chain left a stream source's row blank.
    let sources = config
        .spec
        .sources
        .iter()
        .enumerate()
        .map(|(index, s)| ResolvedPolicySource {
            pvc: s.pvc.as_ref().map(|p| format!("{namespace}/{}", p.name)),
            source_path: kopiur_api::expand::source_kopia_path(s, index, namespace),
        })
        .collect();
    Ok(ResolvedPolicy {
        identity: Some(identity),
        sources,
        // Per-target resolution: the multi-repo `repositories` mirror is
        // assembled across targets by `resolved_policy_mirror`, never here.
        repositories: Vec::new(),
    })
}

/// `error_policy` for the `SnapshotPolicy` controller.
pub fn error_policy(obj: Arc<SnapshotPolicy>, err: &Error, ctx: Arc<Context>) -> Action {
    error_policy_for("SnapshotPolicy", obj.as_ref(), err, &ctx)
}

#[cfg(test)]
mod tests;
