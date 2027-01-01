//! The deletion handler's plan: the facts it gathers, the [`DeletionPlan`] it
//! derives (namespace teardown, schedule / policy cascade guard, prune vs external
//! delete), the owner state it reads, and the effective deletion policy.

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kopiur_api::common::{NamespaceDeletePolicy, ScheduleDeletePolicy};
use kopiur_api::consts::PRUNED_BY_ANNOTATION;
use kopiur_api::snapshot::PrunedBy;
use kopiur_api::{DeletionPolicy, Origin, Snapshot, SnapshotSchedule};
use kube::Resource;

use crate::consts::{API_VERSION, SKIP_SNAPSHOT_CLEANUP_ANNOTATION};

/// The decision the deletion handler must execute. Derived purely from
/// [`DeletionFacts`] — no IO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionPlan {
    /// Run `kopia snapshot delete <id>` (via a short Job) then remove the
    /// finalizer. On failure, stay in `phase: Deleting` and back off — the CR
    /// is NOT dropped (ADR §4.5).
    DeleteSnapshot,
    /// Remove the finalizer without contacting the repository (snapshot stays).
    /// Used by `Retain`.
    RetainSnapshot,
    /// Remove the finalizer without contacting the repository, record the
    /// snapshot orphaned, emit `SnapshotOrphaned`, bump the orphan metric. Used
    /// by `Orphan` and by the `skip-snapshot-cleanup` annotation escape hatch.
    OrphanSnapshot,
    /// Cascade guard fired: external deletion, owner gone/replaced, stamped
    /// policy Retain, effective policy was Delete. Executor = `RetainSnapshot`'s
    /// (release finalizer, no repo contact) PLUS a Warning event
    /// `SnapshotRetainedOnScheduleDelete` + cascade-retained counter — loud
    /// but not an orphan-metric storm. (Executor lands in M4.)
    RetainSnapshotOnScheduleDelete,
    /// A `SnapshotPolicy`-deletion cascade prune (`pruned-by: policy-cascade`,
    /// stamped by the `SnapshotPolicy` finalizer under `onPolicyDelete: Retain`
    /// — M3) whose Snapshot's own effective `deletionPolicy` is `Delete`. The
    /// whole point of the `policy-cascade` stamp is to NEVER contact the
    /// repository, so this is the loud downgrade: same executor shape as
    /// `RetainSnapshot` (release finalizer, no repo contact) PLUS a Warning
    /// event `SnapshotRetainedOnPolicyDelete` + a policy-cascade-retained
    /// counter — loud but not an orphan-metric storm.
    RetainSnapshotOnPolicyDelete,
    /// Mass-deletion breaker: do NO delete work, keep the finalizer, phase
    /// Deleting + `DeletionHeld=True` condition, requeue long. Drained by the
    /// repo ack annotation. (Executor lands in M4.)
    HoldSnapshotDeletion,
}

/// Observed state of the `Snapshot`'s owning `SnapshotSchedule` at finalizer
/// time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerState {
    /// The ownerRef's schedule exists with the SAME uid and is not terminating.
    Alive,
    /// Gone (404), PRESENT BUT TERMINATING (`deletionTimestamp` set — the
    /// `--cascade=foreground` case), or a same-name schedule with a DIFFERENT
    /// uid (deleted-and-recreated; GC still reaps the old children).
    GoneOrReplaced,
    /// No `SnapshotSchedule` controller ownerRef at all (manual, discovered, or
    /// deliberately orphaned via `kubectl delete --cascade=orphan`): the CR's
    /// own `deletionPolicy` is honored, the cascade guard never fires.
    NoScheduleOwner,
}

/// Per-repository mass-deletion breaker verdict for THIS deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    /// Under the repository's threshold (or acknowledged, or the breaker is
    /// disabled): this deletion may proceed.
    Allowed,
    /// At/over the repository's unacked-pending threshold: hold this deletion.
    Held,
}

/// Everything the deletion decision needs. One struct so the decision table is
/// legible at call sites and in tests.
pub struct DeletionFacts<'a> {
    /// Effective (origin-aware) policy — [`effective_deletion_policy`] output,
    /// so `origin: discovered` is already folded to `Retain` here.
    pub policy: DeletionPolicy,
    /// Skip-cleanup + pruned-by are parsed from here.
    pub annotations: &'a BTreeMap<String, String>,
    /// Observed state of the owning `SnapshotSchedule`, if any.
    pub owner: OwnerState,
    /// [`effective_on_schedule_delete`]`(spec.on_schedule_delete)` — absent →
    /// `Retain`.
    pub cascade: ScheduleDeletePolicy,
    /// Whether the `Snapshot`'s own namespace is terminating.
    pub ns_terminating: bool,
    /// The repository's `onNamespaceDelete`; `None` = repo unresolvable while
    /// the namespace terminates (existing forced-orphan fail-safe).
    pub ns_policy: Option<NamespaceDeletePolicy>,
    /// This repository's mass-deletion breaker verdict for this deletion.
    pub breaker: BreakerState,
}

/// Which operator lifecycle pruned this `Snapshot`, parsed from the
/// `pruned-by` annotation. `None` for anything absent or unrecognized — the
/// finalizer must treat that as an EXTERNAL deletion (fail-safe), never guess
/// "operator".
pub fn pruned_by(annotations: &BTreeMap<String, String>) -> Option<PrunedBy> {
    annotations
        .get(PRUNED_BY_ANNOTATION)
        .and_then(|v| PrunedBy::parse(v))
}

/// Decide what to do on deletion. **Exhaustive** over every enum it touches
/// (`DeletionPolicy`, `ScheduleDeletePolicy`, `NamespaceDeletePolicy`,
/// `OwnerState`, `BreakerState`) with no catch-all: a new variant fails to
/// compile until handled here (ADR §5.5).
///
/// Decision order:
/// 1. `SKIP_SNAPSHOT_CLEANUP_ANNOTATION` present → [`OrphanSnapshot`](DeletionPlan::OrphanSnapshot).
///    Absolute — even over `Held` (it deletes nothing and is the documented
///    per-CR drain lever; ADR §4.5).
/// 2. `ns_terminating`:
///    - `ns_policy == None` → `OrphanSnapshot` (existing fail-safe, unchanged).
///    - `Some(Orphan)` → `OrphanSnapshot` (existing default, unchanged).
///    - `Some(Delete)` → [`plan_ns_delete`]: an EXPLICIT repo-level opt-in.
///      Retention/failed-history prunes keep their operator-prune semantics
///      (step 4), but BOTH the schedule cascade guard (step 3 — during ns
///      teardown the schedule is always gone) AND the IMPLICIT `policy-cascade`
///      Retain stamp are overridden: an unstamped OR `policy-cascade`-stamped
///      child resolves as external destructive (step 5, breaker-gated). The
///      policy cleanup finalizer stamps its live children `policy-cascade`
///      during the SAME teardown (default `onPolicyDelete: Retain`), and letting
///      that quiet-retain downgrade win would silently nullify the opt-in and
///      lose off-site data the user asked to reclaim.
/// 3. Cascade guard (only when not ns-terminating): `pruned_by == None && owner
///    == GoneOrReplaced`:
///    - cascade `Retain` && policy `Delete` → `RetainSnapshotOnScheduleDelete`
///    - cascade `Retain` && policy `Retain` → `RetainSnapshot`
///    - cascade `Retain` && policy `Orphan` → `OrphanSnapshot`
///    - cascade `Delete` → fall through (opt-in cascade; still external ⇒
///      breaker applies).
/// 4. Operator prune (`pruned_by == Some(_)`): match `(prune kind, policy)`
///    exhaustively via [`plan_prune`] — see its doc for the full 3×3 table.
///    NEVER held (retention must keep working during an incident; its rate is
///    bounded elsewhere).
/// 5. External destructive (policy Delete): breaker Held →
///    `HoldSnapshotDeletion`; Allowed → `DeleteSnapshot`.
/// 6. External Retain/Orphan → RetainSnapshot/OrphanSnapshot (never held — no
///    repo contact; holding would wedge CR removal for zero protection).
pub fn plan_deletion(f: DeletionFacts<'_>) -> DeletionPlan {
    if f.annotations.contains_key(SKIP_SNAPSHOT_CLEANUP_ANNOTATION) {
        return DeletionPlan::OrphanSnapshot;
    }
    if f.ns_terminating {
        return plan_ns_terminating(&f);
    }
    plan_live_namespace(&f)
}

/// Step 2: namespace-deletion cascade (ADR-0005 §5). `Delete` is an explicit
/// repo-level opt-in that bypasses the schedule cascade guard (step 3) AND
/// overrides the implicit `policy-cascade` Retain stamp (see [`plan_ns_delete`]),
/// but does not bypass the breaker for external destructive deletes.
fn plan_ns_terminating(f: &DeletionFacts<'_>) -> DeletionPlan {
    match f.ns_policy {
        None => DeletionPlan::OrphanSnapshot,
        Some(NamespaceDeletePolicy::Orphan) => DeletionPlan::OrphanSnapshot,
        Some(NamespaceDeletePolicy::Delete) => plan_ns_delete(f),
    }
}

/// Step 2, the `Some(Delete)` arm: an EXPLICIT `onNamespaceDelete: Delete`
/// repo-level opt-in. **Exhaustive over [`PrunedBy`]** (no catch-all): a new
/// prune kind must decide its namespace-teardown fate here.
///
/// - `None` (unstamped) → external destructive ([`plan_external`], breaker-gated).
/// - `Some(PolicyCascade)` → ALSO external destructive. The opt-in is explicit;
///   the `policy-cascade` stamp is IMPLICIT — the `SnapshotPolicy` cleanup
///   finalizer stamps its live children during this SAME namespace teardown,
///   defaulting to `onPolicyDelete: Retain`. Routing that through [`plan_prune`]
///   would hit the quiet-retain downgrade
///   ([`RetainSnapshotOnPolicyDelete`](DeletionPlan::RetainSnapshotOnPolicyDelete))
///   and silently nullify the opt-in, losing off-site data the user asked to
///   reclaim. So an explicit ns-delete opt-in WINS over the implicit stamp.
///   (The retain-wins-ties rule is only for schedule-vs-policy cascade races,
///   NOT for an explicit namespace-delete opt-in.)
/// - `Some(Retention | FailedHistory | ReplicationRetention | ReplacedRun | MissingCopy)` → a
///   genuine operator prune keeps its prune semantics ([`plan_prune`]): never
///   held; effective policy decides.
pub(super) fn plan_ns_delete(f: &DeletionFacts<'_>) -> DeletionPlan {
    match pruned_by(f.annotations) {
        None | Some(PrunedBy::PolicyCascade) => plan_external(f.policy, f.breaker),
        Some(
            p @ (PrunedBy::Retention
            | PrunedBy::FailedHistory
            | PrunedBy::ReplicationRetention
            | PrunedBy::ReplacedRun
            | PrunedBy::MissingCopy),
        ) => plan_prune(p, f.policy),
    }
}

/// Steps 3-6: not namespace-terminating. The cascade guard (step 3) only
/// applies when the owner is gone/replaced; an operator prune bypasses it
/// regardless of owner state (that's step 4, handled inside
/// [`plan_prune_or_external`]).
fn plan_live_namespace(f: &DeletionFacts<'_>) -> DeletionPlan {
    if !cascade_guard_applies(f.owner) || pruned_by(f.annotations).is_some() {
        return plan_prune_or_external(f);
    }
    match plan_cascade_guard(f.cascade, f.policy) {
        Some(plan) => plan,
        None => plan_prune_or_external(f),
    }
}

/// Exhaustive over [`OwnerState`]: only a gone/replaced owner puts the cascade
/// guard in play at all.
fn cascade_guard_applies(owner: OwnerState) -> bool {
    match owner {
        OwnerState::GoneOrReplaced => true,
        OwnerState::Alive | OwnerState::NoScheduleOwner => false,
    }
}

/// Step 3 body. `None` means the opt-in cascade (`cascade == Delete`): the
/// caller falls through to steps 4-6 (still external ⇒ breaker applies).
fn plan_cascade_guard(
    cascade: ScheduleDeletePolicy,
    policy: DeletionPolicy,
) -> Option<DeletionPlan> {
    match cascade {
        ScheduleDeletePolicy::Retain => Some(match policy {
            DeletionPolicy::Delete => DeletionPlan::RetainSnapshotOnScheduleDelete,
            DeletionPolicy::Retain => DeletionPlan::RetainSnapshot,
            DeletionPolicy::Orphan => DeletionPlan::OrphanSnapshot,
        }),
        ScheduleDeletePolicy::Delete => None,
    }
}

/// Steps 4-6: an operator prune (step 4) bypasses the breaker entirely;
/// everything else is external and steps 5-6 apply (the breaker only ever
/// gates `Delete`).
fn plan_prune_or_external(f: &DeletionFacts<'_>) -> DeletionPlan {
    match pruned_by(f.annotations) {
        Some(p) => plan_prune(p, f.policy),
        None => plan_external(f.policy, f.breaker),
    }
}

/// Step 4: operator prune. NEVER held — retention/history-limit pruning must
/// keep working during an incident; its own rate is bounded elsewhere.
///
/// **Exhaustive over both [`PrunedBy`] and [`DeletionPolicy`]** (a flat 6×3
/// match, no catch-all): a new variant of either enum fails to compile until
/// every cell is decided (ADR §5.5).
///
/// | [`PrunedBy`] \\ [`DeletionPolicy`] | `Delete` | `Retain` | `Orphan` |
/// |---|---|---|---|
/// | `Retention` | `DeleteSnapshot` | `RetainSnapshot` | `OrphanSnapshot` |
/// | `FailedHistory` | `DeleteSnapshot` | `RetainSnapshot` | `OrphanSnapshot` |
/// | `PolicyCascade` | [`RetainSnapshotOnPolicyDelete`](DeletionPlan::RetainSnapshotOnPolicyDelete) | `RetainSnapshot` | `OrphanSnapshot` |
/// | `ReplicationRetention` | `DeleteSnapshot` | `RetainSnapshot` | `OrphanSnapshot` |
/// | `ReplacedRun` | `RetainSnapshot` | `RetainSnapshot` | `OrphanSnapshot` |
/// | `MissingCopy` | `RetainSnapshot` | `RetainSnapshot` | `OrphanSnapshot` |
///
/// The `PolicyCascade`/`Delete` cell is the one loud downgrade: a policy
/// cascade prune under `onPolicyDelete: Retain` never contacts the
/// repository, even though the Snapshot's own effective policy asked for
/// `Delete` — that is the entire reason the finalizer stamps `policy-cascade`
/// instead of leaving the annotation absent.
///
/// `ReplacedRun`/`Delete` is the second, quieter downgrade, and it is a
/// **data-safety** cell rather than a policy one. `concurrencyPolicy: Replace`
/// only ever selects UNFINISHED children, so the victim normally owns no kopia
/// snapshot at all and this executor just releases the finalizer either way.
/// The cell matters solely in the (sub-millisecond, after the executor's live
/// phase re-check) window where a `Running` victim commits its manifest between
/// selection and the delete landing: that CR now owns a real, complete backup,
/// and the user asked to cancel an *in-flight* run — not to destroy a finished
/// one. `RetainSnapshot` leaks instead of losing, which is the only defensible
/// direction for backup software.
///
/// `MissingCopy`/`Delete` never deletes either. The replication run saw that this
/// copy's snapshot is gone, so there is nothing to delete, and going to the
/// repository anyway would be destructive: the stale-id self-heal matches on
/// identity and start time, which is exactly what the snapshot's re-made copy
/// has (#935).
///
/// Be precise about what "leaks" means for `ReplacedRun`, because the reclamation is NOT
/// automatic: the kopia snapshot survives with no `Snapshot` CR referencing it,
/// and kopiur does not track it again until the repository's catalog is
/// re-scanned. `catalog.periodicRefresh` is **off by default**
/// (`kopiur_api::common::CatalogBounds`), so nothing re-scans on a timer — the
/// scan happens on a re-bootstrap (a repository spec change), a
/// failure re-probe, or an explicit `catalog-scan-requested-at` request. Only
/// after that scan does the snapshot become a `Discovered` row that adoption and
/// GFS retention can govern. Until then it is untracked repository data, which
/// is the correct trade for never destroying a completed backup.
fn plan_prune(pruned: PrunedBy, policy: DeletionPolicy) -> DeletionPlan {
    match (pruned, policy) {
        (PrunedBy::Retention, DeletionPolicy::Delete) => DeletionPlan::DeleteSnapshot,
        (PrunedBy::Retention, DeletionPolicy::Retain) => DeletionPlan::RetainSnapshot,
        (PrunedBy::Retention, DeletionPolicy::Orphan) => DeletionPlan::OrphanSnapshot,
        (PrunedBy::FailedHistory, DeletionPolicy::Delete) => DeletionPlan::DeleteSnapshot,
        (PrunedBy::FailedHistory, DeletionPolicy::Retain) => DeletionPlan::RetainSnapshot,
        (PrunedBy::FailedHistory, DeletionPolicy::Orphan) => DeletionPlan::OrphanSnapshot,
        (PrunedBy::PolicyCascade, DeletionPolicy::Delete) => {
            DeletionPlan::RetainSnapshotOnPolicyDelete
        }
        (PrunedBy::PolicyCascade, DeletionPolicy::Retain) => DeletionPlan::RetainSnapshot,
        (PrunedBy::PolicyCascade, DeletionPolicy::Orphan) => DeletionPlan::OrphanSnapshot,
        // A SnapshotReplication's own retention prune of its dest-side copies:
        // an operator prune exactly like `Retention` (bounded, deliberate,
        // never held). Copy CRs are minted with `deletionPolicy: Delete`, so
        // the `Delete` cell is the one that fires in practice.
        (PrunedBy::ReplicationRetention, DeletionPolicy::Delete) => DeletionPlan::DeleteSnapshot,
        (PrunedBy::ReplicationRetention, DeletionPolicy::Retain) => DeletionPlan::RetainSnapshot,
        (PrunedBy::ReplicationRetention, DeletionPolicy::Orphan) => DeletionPlan::OrphanSnapshot,
        // `concurrencyPolicy: Replace` cancelling an in-flight run. The victim
        // is unfinished by construction (no manifest, so the executor just
        // releases the finalizer); `Retain` on the `Delete` cell is the guard
        // for the race where it committed one after all — never destroy a
        // backup that finished while we were deciding to cancel it.
        (PrunedBy::ReplacedRun, DeletionPolicy::Delete | DeletionPolicy::Retain) => {
            DeletionPlan::RetainSnapshot
        }
        (PrunedBy::ReplacedRun, DeletionPolicy::Orphan) => DeletionPlan::OrphanSnapshot,
        // The copy's snapshot is already gone; its re-made copy must not follow.
        (PrunedBy::MissingCopy, DeletionPolicy::Delete | DeletionPolicy::Retain) => {
            DeletionPlan::RetainSnapshot
        }
        (PrunedBy::MissingCopy, DeletionPolicy::Orphan) => DeletionPlan::OrphanSnapshot,
    }
}

/// Steps 5-6: external destructive/non-destructive. `Retain`/`Orphan` never
/// contact the repository, so holding them would wedge CR removal for zero
/// protection — only `Delete` consults the breaker.
pub(super) fn plan_external(policy: DeletionPolicy, breaker: BreakerState) -> DeletionPlan {
    match policy {
        DeletionPolicy::Delete => match breaker {
            BreakerState::Held => DeletionPlan::HoldSnapshotDeletion,
            BreakerState::Allowed => DeletionPlan::DeleteSnapshot,
        },
        DeletionPolicy::Retain => DeletionPlan::RetainSnapshot,
        DeletionPolicy::Orphan => DeletionPlan::OrphanSnapshot,
    }
}

/// The `Snapshot`'s `SnapshotSchedule` controller ownerRef, if any (apiVersion
/// group matches ours, kind == `SnapshotSchedule`).
pub fn schedule_owner_ref(backup: &Snapshot) -> Option<&OwnerReference> {
    backup
        .metadata
        .owner_references
        .as_deref()?
        .iter()
        .find(|o| o.api_version == API_VERSION && o.kind == "SnapshotSchedule")
}

/// Classify the fetched schedule (`None` = 404) against the ownerRef.
/// Present-but-terminating or uid-mismatched ⇒ [`GoneOrReplaced`](OwnerState::GoneOrReplaced).
pub fn owner_state_from(fetched: Option<&SnapshotSchedule>, owner: &OwnerReference) -> OwnerState {
    let Some(sched) = fetched else {
        return OwnerState::GoneOrReplaced;
    };
    let same_uid = sched.meta().uid.as_deref() == Some(owner.uid.as_str());
    let terminating = sched.meta().deletion_timestamp.is_some();
    if same_uid && !terminating {
        OwnerState::Alive
    } else {
        OwnerState::GoneOrReplaced
    }
}

/// The `SnapshotRetainedOnScheduleDelete` Warning event message for
/// [`DeletionPlan::RetainSnapshotOnScheduleDelete`]'s executor. Names the CR,
/// states that the kopia snapshot was kept, and says how it comes back:
/// rediscovered on the *next catalog scan* (not a promise of "within the
/// refresh interval" — `periodicRefresh` is off by default, so nothing runs on
/// a timer unless the user turned it on; the real triggers are a bootstrap, a
/// spec change, or a recreated policy's automatic scan request), then
/// auto-adopted by default once a matching `SnapshotPolicy` exists. Pure so
/// the wording is unit-tested.
pub fn schedule_cascade_retained_message(namespace: &str, name: &str) -> String {
    format!(
        "Snapshot `{namespace}/{name}` was removed but its kopia snapshot was kept, because \
         its SnapshotSchedule is gone and `onScheduleDelete` is `Retain`. The next catalog scan \
         rediscovers it, and it is auto-adopted once a matching SnapshotPolicy exists. To delete \
         kopia snapshots with their schedule, set `spec.deletion.onScheduleDelete: Delete`."
    )
}

/// The `SnapshotRetainedOnPolicyDelete` Warning event message for
/// [`DeletionPlan::RetainSnapshotOnPolicyDelete`]'s executor. Names the CR,
/// states what became of the kopia snapshot — retained in the repository, or
/// (`snapshot_recorded == false`) never completed at all because the run was
/// cancelled mid-flight before any kopia snapshot existed — that it (or any
/// future one matching the same identity) will be rediscoverable/adoptable,
/// and the opt-in for users who wanted the cascade to actually delete
/// kopia-side data. Pure so both phrasings are unit-tested.
pub fn policy_cascade_retained_message(
    namespace: &str,
    name: &str,
    snapshot_recorded: bool,
) -> String {
    let outcome = if snapshot_recorded {
        "its kopia snapshot was kept in the repository"
    } else {
        "the run was cancelled mid-flight and never completed a kopia snapshot"
    };
    format!(
        "Snapshot `{namespace}/{name}` was removed without deleting data because its \
         SnapshotPolicy is gone and `onPolicyDelete` is `Retain`: {outcome}. Any kopia snapshot \
         stays rediscoverable/adoptable by a matching SnapshotPolicy. To delete kopia snapshots \
         with their policy, set `spec.deletion.onPolicyDelete: Delete`."
    )
}

/// Effective cascade policy for a `Snapshot`: the stamped value, else `Retain`
/// (covers pre-upgrade + manual + discovered — all safe).
pub fn effective_on_schedule_delete(stamped: Option<ScheduleDeletePolicy>) -> ScheduleDeletePolicy {
    stamped.unwrap_or_default()
}

/// Compute the effective `DeletionPolicy` for a `Snapshot`, honoring the
/// origin-aware default (ADR §4.5): discovered backups are forced to `Retain`,
/// produced backups default to `Delete` when unset.
///
/// `origin` is [`resolve_origin`](super::resolve_origin)'s output: `None` means the row carries an
/// origin marker this build cannot parse — forced `Retain`, exactly like
/// `Discovered`. Conservative in the only direction that matters for backup
/// software: the finalizer of a row we cannot classify must never contact the
/// repository and delete a manifest that may belong to someone else, while
/// `Retain` still releases the CR (never wedges deletion).
pub fn effective_deletion_policy(
    spec_policy: Option<DeletionPolicy>,
    origin: Option<Origin>,
) -> DeletionPolicy {
    match origin {
        // Discovered snapshots are never ours to delete — forced Retain. An
        // UNPARSEABLE origin gets the same treatment (see doc above).
        Some(Origin::Discovered) | None => DeletionPolicy::Retain,
        // Adopted rows are managed like any produced backup: same fallback
        // default. Replicated copies too — the replication run minted the
        // dest-side manifest AND stamps `deletionPolicy: Delete` at create, so
        // the produced-row default is the correct fallback.
        Some(Origin::Scheduled | Origin::Manual | Origin::Adopted | Origin::Replicated) => {
            spec_policy.unwrap_or(DeletionPolicy::Delete)
        }
    }
}
