//! The retention plan (`GET …/retention`): every snapshot competing for the
//! same buckets, and the refusals when no plan can be served.

use std::sync::Arc;

use chrono::{DateTime, Utc};

use kopiur_api::retention::{retention_buckets, retention_view, select_kept};
use kopiur_api::snapshot_policy::is_multi_repo;
use kopiur_api::{Snapshot, SnapshotPolicy};
use kopiur_ui_model::views::{PolicyRef, RetentionBucket, RetentionCandidate, RetentionPlan};

use crate::api::problem::{ApiError, problem};

use super::{bucket_rules, policy_population, selected_by_policy};

/// **Pure.** The rows a plan for `snap` competes over: the policy's population,
/// with the subject deduplicated out and then pushed back in.
///
/// The peer set may or may not already contain the subject, depending on how the
/// caller assembled it, and a duplicate would let one row compete with itself
/// for its own keep slot.
///
/// One assembly, two readers — [`view_retention_plan`] renders it and
/// [`plan_candidate_count`] measures it — so the cap counts exactly the rows
/// that would be rendered rather than an approximation of them.
fn plan_population<'a>(
    snap: &'a Snapshot,
    policy_name: &str,
    peers: &'a [Arc<Snapshot>],
) -> Vec<&'a Snapshot> {
    let target = snap.metadata.name.as_deref();
    let mut population: Vec<&Snapshot> = policy_population(peers, policy_name)
        .filter(|p| p.metadata.name.as_deref() != target)
        .collect();
    population.push(snap);
    population
}

/// **Pure.** How many candidates a plan for `snap` would carry — the number
/// [`plan_too_large`] is measured against.
///
/// Counted through `retention_buckets`, so rows the prune would not evaluate
/// (wrong phase, no provenance, terminating) are not counted: the cap bounds the
/// *response*, and those rows never reach it.
pub fn plan_candidate_count(
    snap: &Snapshot,
    policy: &SnapshotPolicy,
    peers: &[Arc<Snapshot>],
) -> usize {
    let policy_name = policy.metadata.name.clone().unwrap_or_default();
    let population = plan_population(snap, &policy_name, peers);
    retention_buckets(&population, is_multi_repo(&policy.spec))
        .values()
        .map(Vec::len)
        .sum()
}

/// **Pure.** Every snapshot competing for the same buckets as `snap`, with the
/// verdict today's selection gives each.
///
/// The population, the bucketing and the selection are all the prune's own — see
/// [`view_retention_preview`] for why sharing them is the whole point — and this
/// simply reports EVERY bucket rather than only the subject's, because the
/// screen it feeds is "which snapshots will this policy keep", not "will it keep
/// this one".
///
/// `namespace` is the namespace `peers` was listed in — the **policy's**, which
/// is where the prune enumerates, and which every candidate therefore shares.
///
/// `None` when `snap` is not in the GFS population at all (a `Pending`,
/// `Failed`, `Unchanged` or `Deleting` row, or one with no controller-written
/// provenance), or when the prune for this policy would not select it
/// ([`selected_by_policy`]). The subject has to be in the set for the plan to be
/// *about* it; answering with a plan it does not appear in would read as "your
/// snapshot is being pruned".
///
/// [`view_retention_preview`]: super::view_retention_preview
pub fn view_retention_plan(
    snap: &Snapshot,
    namespace: &str,
    policy: &SnapshotPolicy,
    peers: &[Arc<Snapshot>],
    now: DateTime<Utc>,
) -> Option<RetentionPlan> {
    let target = snap.metadata.name.clone()?;
    retention_view(snap)?;
    let policy_name = policy.metadata.name.clone().unwrap_or_default();
    if !selected_by_policy(snap, &policy_name) {
        return None;
    }

    let policy_is_multi = is_multi_repo(&policy.spec);
    let population = plan_population(snap, &policy_name, peers);

    // An absent `spec.retention` is not "prune everything": the operator only
    // runs a selection when retention is configured, so the honest plan is every
    // candidate kept, flagged `unbounded` so the SPA can say why.
    let retention = policy.spec.retention.clone().unwrap_or_default();
    let unbounded = policy.spec.retention.is_none();

    let buckets = retention_buckets(&population, policy_is_multi)
        .into_iter()
        .map(|(key, mut rows)| {
            // The selection kernel's own order: newest first, ties broken by id.
            rows.sort_by(|a, b| {
                b.end_time
                    .cmp(&a.end_time)
                    .then_with(|| a.name.cmp(&b.name))
            });
            let kept: std::collections::BTreeSet<String> = if unbounded {
                rows.iter().map(|v| v.name.clone()).collect()
            } else {
                select_kept(&rows, &retention).keep.into_iter().collect()
            };
            let mut rules = if unbounded {
                std::collections::BTreeMap::new()
            } else {
                bucket_rules(&rows, &retention)
            };
            RetentionBucket {
                candidates: rows
                    .into_iter()
                    .map(|v| RetentionCandidate {
                        kept: kept.contains(&v.name),
                        rules: rules.remove(&v.name).unwrap_or_default(),
                        subject: v.name == target,
                        end_time: v.end_time.to_rfc3339(),
                        pinned: v.pinned,
                        namespace: namespace.to_string(),
                        name: v.name,
                    })
                    .collect(),
                key,
            }
        })
        .collect();

    Some(RetentionPlan {
        buckets,
        policy: PolicyRef {
            namespace: policy
                .metadata
                .namespace
                .clone()
                .unwrap_or_else(|| namespace.to_string()),
            name: policy.metadata.name.clone().unwrap_or_default(),
        },
        computed_at: now.to_rfc3339(),
        unbounded,
    })
}

/// The 422 a retention plan answers when the policy's population is larger than
/// this deployment will assemble.
///
/// A refusal, never a truncation — and deliberately not `limit`/`offset` over
/// candidates either. A partial bucket misreports which rows are kept: the
/// verdicts in a GFS bucket are decided by the whole bucket competing, so half a
/// bucket is not half an answer, it is a different answer. Showing one would be
/// exactly the lie this endpoint exists to prevent.
///
/// The cap is `KOPIUR_UI_SNAPSHOT_LIST_CAP`, the same knob `/snapshots` already
/// refuses on, so an operator has one number to reason about rather than two.
pub(super) fn plan_too_large(candidates: usize, cap: usize) -> ApiError {
    problem(
        422,
        "plan-too-large",
        format!(
            "This policy has {candidates} snapshots, more than the {cap} this UI will plan at \
             once."
        ),
        "A plan must show each bucket whole; a partial one would show the wrong keeps and \
         prunes.",
        format!(
            "browse the rows with /api/v1/snapshots?policy=<name>, or raise \
             KOPIUR_UI_SNAPSHOT_LIST_CAP above {candidates}"
        ),
    )
}

/// The 422 for a snapshot no `SnapshotPolicy` governs, or whose policy this
/// caller cannot read.
///
/// Two causes, one status, deliberately different text: "this snapshot has no
/// recipe" and "you cannot see its recipe" send a user to two different places.
pub(super) fn no_governing_policy(snap: &Snapshot, namespace: &str, name: &str) -> ApiError {
    match snap.spec.policy_ref.as_ref() {
        None => problem(
            422,
            "no-retention-policy",
            format!("Snapshot {namespace}/{name} is not governed by a SnapshotPolicy."),
            "Retention comes from a SnapshotPolicy, and this snapshot names none.",
            "check the repository's catalog settings, or set spec.policyRef",
        ),
        Some(policy_ref) => problem(
            422,
            "no-retention-policy",
            format!(
                "The SnapshotPolicy {} that governs {namespace}/{name} could not be read.",
                policy_ref.name
            ),
            "It was deleted, or you may not read SnapshotPolicies in that namespace.",
            "ask for `get` on snapshotpolicies in that namespace, or check the policy still \
             exists",
        ),
    }
}

/// The 422 for a snapshot the prune does not evaluate at all.
///
/// Two reasons, deliberately different text, because they send a user to two
/// different places: the row is outside the GFS population (wrong phase, or no
/// controller-written provenance), or it is outside *this policy's* population
/// (the `CONFIG_LABEL` the prune selects on does not name this policy, which is
/// what a snapshot mid-adoption looks like).
pub(super) fn not_retention_governed(
    snap: &Snapshot,
    policy: &SnapshotPolicy,
    namespace: &str,
    name: &str,
) -> ApiError {
    use kopiur_api::common::PhaseLabel as _;
    let policy_name = policy.metadata.name.clone().unwrap_or_default();
    if retention_view(snap).is_some() && !selected_by_policy(snap, &policy_name) {
        return problem(
            422,
            "not-retention-governed",
            format!(
                "Snapshot {namespace}/{name} names SnapshotPolicy {policy_name}, but the \
                 policy's retention does not select it yet."
            ),
            "Its kopiur config label does not name this policy yet; it is still being adopted.",
            "wait for the adoption to finish, then open the plan again",
        );
    }
    let phase = snap
        .status
        .as_ref()
        .and_then(|s| s.phase.as_ref())
        .map(|p| p.label().to_string())
        .unwrap_or_else(|| "unreconciled".to_string());
    problem(
        422,
        "not-retention-governed",
        format!("Snapshot {namespace}/{name} is {phase}, so GFS retention does not evaluate it."),
        "Only succeeded snapshots count toward retention.",
        "open the retention plan from a succeeded snapshot of the same policy",
    )
}
