//! Fact-gathering for the deletion path: the owner state, the mass-deletion
//! breaker, and the assembled [`DeletionFacts`] that [`plan_deletion`] decides on.

use std::sync::Arc;

use k8s_openapi::api::core::v1::ObjectReference;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::runtime::reflector::ObjectRef;
use kube::{Api, ResourceExt};

use kopiur_api::common::{NamespaceDeletePolicy, RepositoryRef};
use kopiur_api::{DeletionPolicy, Snapshot, SnapshotSchedule};

use crate::consts::{ACKNOWLEDGE_MASS_DELETION_ACTION, INVALID_MASS_DELETION_ACK_REASON};
use crate::context::Context;
use crate::error::Result;
use crate::io::{self, ResolvedRepository};

use super::{
    BreakerState, DeletionFacts, DeletionPlan, OwnerState, breaker_state, counts_toward_breaker,
    effective_on_schedule_delete, hint_deletion_blocker, kept_on_its_own, newest_pending_deletion,
    owner_state_from, parse_mass_deletion_ack, pending_candidate_namespaces, pending_members,
    pinned_repo_key, plan_deletion, pruned_by, repo_mass_deletion_condition,
    resolve_repo_for_deletion, resolve_terminating_namespaces, schedule_owner_ref,
    unacked_breaker_count,
};

/// The gathered facts + decided plan for [`handle_deletion`]. Splitting the
/// branchy fact-gathering out of `handle_deletion` keeps that executor under the
/// cognitive-complexity ratchet.
pub(super) enum DeletionOutcome {
    /// The snapshot reflector store is unset or not yet synced while this CR is
    /// external-destructive: requeue WITHOUT any destructive work and WITHOUT
    /// stamping `DeletionHeld` — a transient startup state, not a breaker trip.
    StoresNotSynced,
    /// A decided plan (boxed — the resolved [`ResolvedRepository`] is large, and
    /// the `StoresNotSynced` variant carries nothing).
    Decided(Box<DeletionDecision>),
}

/// The decided deletion plan plus the executor inputs it needs. `resolved`
/// carries the repository resolution (needed by [`DeletionPlan::DeleteSnapshot`]);
/// `hold` the breaker context (present only when the plan is
/// [`DeletionPlan::HoldSnapshotDeletion`]).
pub(super) struct DeletionDecision {
    pub(super) plan: DeletionPlan,
    pub(super) resolved: Option<Result<(RepositoryRef, ResolvedRepository)>>,
    pub(super) hold: Option<HoldContext>,
}

/// The context the [`DeletionPlan::HoldSnapshotDeletion`] executor needs to
/// compose its actionable what/why/fix message.
pub(super) struct HoldContext {
    pub(super) repo_ref: RepositoryRef,
    pub(super) pending: usize,
    pub(super) threshold: u32,
    /// The newest pending `deletionTimestamp` for the repo (RFC3339) — the value
    /// to copy into the `allow-mass-deletion` ack to release the whole wave.
    pub(super) ack_value: String,
}

/// The store-gated mass-deletion breaker computation for one external-destructive
/// CR.
pub(super) enum BreakerCompute {
    /// Snapshot store unset or not synced → the caller requeues without work.
    NotSynced,
    /// Computed: the verdict plus the context to compose a Hold message.
    Done {
        state: BreakerState,
        pending: usize,
        threshold: u32,
        ack_value: Option<String>,
    },
}

/// Observed owner state of the deleting `Snapshot`'s `SnapshotSchedule` (M4: the
/// real GET the M2 call site deferred). An operator prune makes the owner
/// IRRELEVANT (`pruned_by` bypasses the cascade guard), so the GET is skipped and
/// `Alive` returned — the guard never consults it, so any non-`GoneOrReplaced`
/// value is correct. Otherwise the ownerRef is resolved via the schedule
/// reflector store (only when populated AND synced — a store miss is a
/// trustworthy 404 only then), falling back to a live `get_opt`, and classified
/// by [`owner_state_from`] (404 / terminating / uid-mismatch ⇒ `GoneOrReplaced`).
pub(super) async fn resolve_owner_state(
    ctx: &Context,
    backup: &Snapshot,
    namespace: &str,
) -> Result<OwnerState> {
    if pruned_by(backup.annotations()).is_some() {
        return Ok(OwnerState::Alive);
    }
    let Some(owner) = schedule_owner_ref(backup) else {
        return Ok(OwnerState::NoScheduleOwner);
    };
    if let Some(store) = ctx.synced_schedule_store() {
        let fetched = store.get(&ObjectRef::<SnapshotSchedule>::new(&owner.name).within(namespace));
        return Ok(owner_state_from(fetched.as_deref(), owner));
    }
    let api: Api<SnapshotSchedule> = Api::namespaced(ctx.client.clone(), namespace);
    let fetched = api.get_opt(&owner.name).await?;
    Ok(owner_state_from(fetched.as_ref(), owner))
}

/// Build the `owner_lookup` for [`pending_members`] from the schedule reflector
/// store. When the store is unset or not synced, EVERY CR resolves to `Alive` —
/// a conservative OVER-count (cascade-guarded CRs that would otherwise be
/// excluded stay counted), so the breaker trips EARLIER, the fail-safe direction.
pub(crate) fn schedule_owner_lookup(ctx: &Context) -> impl Fn(&Snapshot) -> OwnerState {
    let store = ctx.synced_schedule_store().cloned();
    move |backup: &Snapshot| {
        let Some(owner) = schedule_owner_ref(backup) else {
            return OwnerState::NoScheduleOwner;
        };
        match &store {
            Some(store) => {
                let ns = backup.namespace().unwrap_or_default();
                let fetched =
                    store.get(&ObjectRef::<SnapshotSchedule>::new(&owner.name).within(&ns));
                owner_state_from(fetched.as_deref(), owner)
            }
            None => OwnerState::Alive,
        }
    }
}

/// Fold the non-blocking `MassDeletionHeld` condition (ADR-0005 §6; mirrors
/// `IndexBlobHealth` — alert-only, never flips `Ready`) into `existing` from the
/// LIVE pending count for `repo_ref`, read from the shared `Snapshot` reflector
/// store. Returns `existing` UNCHANGED when the store is unset or not synced —
/// skip silently: the deletion path is the source of truth, this repo-side write
/// is an alert-only mirror on the repo's own reconcile cadence. Shared by both
/// repository kinds (the caller supplies its own `RepositoryRef` and raw ack).
///
/// A bad ack is NOT warned about here (the deletion path already publishes
/// `InvalidMassDeletionAck`); it is simply treated as absent for the count.
///
/// `on_namespace_delete` is the repository's cascade policy: the count is
/// evaluated in each member's real `(ns_terminating, ns_policy)` form (resolving
/// terminating state over the pending-delete candidates — only CONFIRMED-terminating
/// namespaces count as terminating here), so this alert-only mirror agrees with the
/// authoritative deletion-path breaker even during a namespace teardown — a
/// `policy-cascade`-stamped child that flips to a destructive external delete under
/// `onNamespaceDelete: Delete` is counted here too. Conversely, a terminating-ns
/// member whose real plan is `OrphanSnapshot` (`onNamespaceDelete: Orphan`) is NOT
/// counted toward the breaker — the mirror softens correctly during Orphan
/// teardowns. The candidate set is bounded by the CRs actually being deleted, so the
/// namespace reads are near-zero in steady state.
///
/// Snapshots a kopia server keeps count here, though they hold up nobody else
/// ([`counted_for`]): they need the acknowledgement themselves before the next try.
pub(crate) async fn repo_mass_deletion_conditions(
    ctx: &Context,
    repo_ref: &RepositoryRef,
    raw_ack: Option<&str>,
    deletion_protection: Option<&kopiur_api::common::DeletionProtectionSpec>,
    on_namespace_delete: NamespaceDeletePolicy,
    existing: &[Condition],
    generation: Option<i64>,
) -> Vec<Condition> {
    let Some(store) = ctx.synced_snapshot_store() else {
        return existing.to_vec();
    };
    let now = chrono::Utc::now();
    let (ack, _invalid) = parse_mass_deletion_ack(raw_ack, now);
    let threshold = kopiur_api::consts::effective_mass_deletion_threshold(deletion_protection);
    let state = store.state();
    let key = pinned_repo_key(repo_ref);
    // Only CONFIRMED-terminating namespaces feed the count-as-terminating plan
    // evaluation; an unreadable namespace must not flip a retain child into a
    // counted destructive delete (C1).
    let terminating =
        resolve_terminating_namespaces(ctx, &pending_candidate_namespaces(&state, &key)).await;
    let members = pending_members(
        &state,
        &key,
        schedule_owner_lookup(ctx),
        &terminating.confirmed,
        on_namespace_delete,
    );
    let unacked = unacked_breaker_count(&members, ack);
    let newest = newest_pending_deletion(&members).map(|d| d.to_rfc3339());
    let cond = repo_mass_deletion_condition(repo_ref, unacked, threshold, newest.as_deref());
    io::upsert_condition(
        existing,
        crate::consts::MASS_DELETION_HELD_CONDITION,
        cond.held,
        cond.reason,
        &cond.message,
        generation,
    )
}

/// The Snapshots that count when the breaker looks at the deletion of `backup`.
///
/// Leaves out the others that are kept on their own ([`kept_on_its_own`]), so they do not
/// hold up `backup`. They were tried one at a time under this very exception, so as a
/// crowd they never passed the breaker. When it is the turn of one of them again, all of
/// them count.
fn counted_for(backup: &Snapshot, mut state: Vec<Arc<Snapshot>>) -> Vec<Arc<Snapshot>> {
    if !kept_on_its_own(backup) {
        state.retain(|s| !kept_on_its_own(s));
    }
    state
}

/// The `allow-mass-deletion` `InvalidMassDeletionAck` Warning, published on the
/// repository CR (the deletion path only holds a [`ResolvedRepository`], so the
/// `ObjectReference` is rebuilt from its stable owner fields — no
/// `resourceVersion`, so the Recorder aggregates repeats).
pub(super) async fn publish_invalid_ack_event(ctx: &Context, repo: &ResolvedRepository) {
    let o = &repo.owner_ref;
    let regarding = ObjectReference {
        api_version: Some(o.api_version.clone()),
        kind: Some(o.kind.clone()),
        name: Some(o.name.clone()),
        uid: Some(o.uid.clone()),
        namespace: repo.repo_namespace.clone(),
        ..Default::default()
    };
    io::publish_warning_event_on_ref(
        ctx,
        &regarding,
        INVALID_MASS_DELETION_ACK_REASON,
        ACKNOWLEDGE_MASS_DELETION_ACTION,
        &format!(
            "the `{}` annotation on this repository is not a valid RFC3339 timestamp, so it is \
             ignored and deletions stay held. Fix: set it to an RFC3339 time, such as the value in \
             the held Snapshots' events.",
            crate::consts::ALLOW_MASS_DELETION_ANNOTATION
        ),
    )
    .await;
}

/// Compute the mass-deletion breaker verdict for a deleting external-destructive
/// CR, gated on the snapshot store being SYNCED (fail-safe: a cold cache is never
/// read as "nothing pending"). Counts this repo's unacked external pending
/// deletions ([`pending_members`] + [`unacked_breaker_count`]) and surfaces the
/// newest pending `deletionTimestamp` for the ack command. An unparseable
/// `allow-mass-deletion` ack is ignored (breaker NOT disarmed) and an
/// `InvalidMassDeletionAck` Warning is published on the repository.
pub(super) async fn resolve_breaker(
    ctx: &Context,
    backup: &Snapshot,
    repo_ref: &RepositoryRef,
    repo: &ResolvedRepository,
) -> BreakerCompute {
    let Some(store) = ctx.synced_snapshot_store() else {
        return BreakerCompute::NotSynced;
    };
    let now = chrono::Utc::now();
    let (ack, invalid) = parse_mass_deletion_ack(repo.mass_deletion_ack.as_deref(), now);
    if invalid {
        publish_invalid_ack_event(ctx, repo).await;
    }
    let threshold =
        kopiur_api::consts::effective_mass_deletion_threshold(repo.deletion_protection.as_ref());
    let state = counted_for(backup, store.state());
    let key = pinned_repo_key(repo_ref);
    // Count in the REAL `(ns_terminating, ns_policy)` form so an external
    // destructive delete that only arises under an `onNamespaceDelete: Delete`
    // namespace teardown (a `policy-cascade`-stamped child) is counted — and thus
    // can HOLD the wave — exactly like an unstamped external child. Only
    // CONFIRMED-terminating namespaces count as terminating; an unreadable one
    // stays retain-form for plan/count (C1), matching the self-CR path's
    // `unwrap_or(false)`.
    let terminating =
        resolve_terminating_namespaces(ctx, &pending_candidate_namespaces(&state, &key)).await;
    let members = pending_members(
        &state,
        &key,
        schedule_owner_lookup(ctx),
        &terminating.confirmed,
        repo.on_namespace_delete,
    );
    let pending = unacked_breaker_count(&members, ack);
    let ack_value = newest_pending_deletion(&members).map(|d| d.to_rfc3339());
    let deletion_ts = backup
        .metadata
        .deletion_timestamp
        .as_ref()
        .and_then(|t| chrono::DateTime::from_timestamp(t.0.as_second(), 0))
        .unwrap_or(now);
    let state = breaker_state(pending, threshold, deletion_ts, ack);
    BreakerCompute::Done {
        state,
        pending,
        threshold,
        ack_value,
    }
}

/// Assemble [`DeletionFacts`] and decide the [`DeletionPlan`] for
/// [`handle_deletion`] with REAL facts (M4): the owning schedule's live state
/// ([`resolve_owner_state`]) and this repository's mass-deletion breaker verdict
/// ([`resolve_breaker`]). Kept in its own fn so `handle_deletion` stays a thin
/// executor under the complexity ratchet.
pub(super) async fn gather_deletion_facts(
    ctx: &Context,
    backup: &Snapshot,
    namespace: &str,
    policy: DeletionPolicy,
    ns_terminating: bool,
) -> Result<DeletionOutcome> {
    let owner = resolve_owner_state(ctx, backup, namespace).await?;
    let cascade = effective_on_schedule_delete(backup.spec.on_schedule_delete);
    let annotations = backup.annotations();
    // Build `DeletionFacts` for a given `(breaker, ns_terminating, ns_policy)` —
    // the other four fields are fixed for this CR (the `annotations` reference is
    // `Copy`, so this closure is callable repeatedly).
    let mk =
        |breaker: BreakerState, ns_t: bool, ns_p: Option<NamespaceDeletePolicy>| DeletionFacts {
            policy,
            annotations,
            owner,
            cascade,
            ns_terminating: ns_t,
            ns_policy: ns_p,
            breaker,
        };

    // Would a per-CR delete run in the live-namespace form? Gates resolving the
    // repository (needed for the ns policy, to place/build the Job, and the
    // breaker repo_key). The repository is ALSO always resolved while the
    // namespace terminates (below), so `ns_policy` is available whenever the real
    // `(ns_terminating, ns_policy)` form needs it.
    let would_delete = matches!(
        plan_deletion(mk(BreakerState::Allowed, false, None)),
        DeletionPlan::DeleteSnapshot
    );

    let resolved = if ns_terminating || would_delete {
        Some(resolve_repo_for_deletion(ctx, backup, namespace).await)
    } else {
        None
    };
    // A repository that cannot be used as it is stored still exists, and somebody will
    // edit it. Reading that as "no policy" would release the finalizer of every Snapshot
    // of a terminating namespace, so it holds them, unless the plan is the same under any
    // policy.
    let policy_decides = matches!(
        plan_deletion(mk(
            BreakerState::Allowed,
            true,
            Some(NamespaceDeletePolicy::Delete)
        )),
        DeletionPlan::DeleteSnapshot
    );
    let resolved = match resolved {
        Some(Err(e)) if ns_terminating && policy_decides && e.repository_unusable().is_some() => {
            return Err(hint_deletion_blocker(e, namespace, &backup.name_any()));
        }
        resolved => resolved,
    };
    let ns_policy = resolved
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|(_, repo)| repo.on_namespace_delete);

    // Does the breaker apply to THIS deletion (external destructive Delete)?
    // Computed in the REAL `(ns_terminating, ns_policy)` form — NOT the stable
    // `false` form — so an external destructive delete that only arises under a
    // namespace teardown with `onNamespaceDelete: Delete` (e.g. a
    // `policy-cascade`-stamped child whose namespace a human deleted with the
    // explicit opt-in) counts toward / is held by the breaker exactly like an
    // unstamped external child. In the live-namespace case `ns_terminating` is
    // false and `plan_deletion` ignores `ns_policy`, so this equals the old form.
    let breaker_applies =
        counts_toward_breaker(mk(BreakerState::Allowed, ns_terminating, ns_policy));

    // Breaker: only for an external-destructive CR, and only once the repository
    // resolved (its `repo_key` scopes the pending count). A repo that can no
    // longer resolve leaves the breaker `Allowed` — the DeleteSnapshot executor
    // requeues on the resolve error, so nothing is deleted (fail-safe).
    let mut breaker = BreakerState::Allowed;
    let mut breaker_ctx: Option<(usize, u32, Option<String>)> = None;
    if breaker_applies
        && let Some((repo_ref, repo)) = resolved.as_ref().and_then(|r| r.as_ref().ok())
    {
        match resolve_breaker(ctx, backup, repo_ref, repo).await {
            BreakerCompute::NotSynced => return Ok(DeletionOutcome::StoresNotSynced),
            BreakerCompute::Done {
                state,
                pending,
                threshold,
                ack_value,
            } => {
                breaker = state;
                breaker_ctx = Some((pending, threshold, ack_value));
            }
        }
    }

    let plan = plan_deletion(mk(breaker, ns_terminating, ns_policy));
    // A Hold plan carries the breaker context so its executor can compose the
    // actionable message (`Hold ⟹ breaker_applies ⟹ resolved Ok ⟹ ctx Some`).
    let hold = if plan == DeletionPlan::HoldSnapshotDeletion {
        resolved
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .zip(breaker_ctx)
            .map(
                |((repo_ref, _), (pending, threshold, ack_value))| HoldContext {
                    repo_ref: repo_ref.clone(),
                    pending,
                    threshold,
                    ack_value: ack_value.unwrap_or_else(|| chrono::Utc::now().to_rfc3339()),
                },
            )
    } else {
        None
    };
    Ok(DeletionOutcome::Decided(Box::new(DeletionDecision {
        plan,
        resolved,
        hold,
    })))
}
