//! Minting a slot's scheduled `Snapshot`s: one per (target policy × source
//! member × repository), with the fan-out cap, the inherited
//! `defaultDeletionPolicy`, and the fire-into-a-terminating-object guard.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use kube::runtime::reflector::ObjectRef;
use kube::{Api, ResourceExt};

use kopiur_api::common::{DeletionPolicy, PolicyRef, RepositoryRef, ScheduleDeletePolicy};
use kopiur_api::consts::{SLOT_ANNOTATION, SLOT_SIZE_ANNOTATION};
use kopiur_api::snapshot::SnapshotSpec;
use kopiur_api::{Snapshot, SnapshotPolicy, SnapshotSchedule};

#[cfg(doc)]
use super::children_needing_cascade_stamp;
use super::resolve::target_policy_refs;
use super::{MintCell, mint_cells};
use crate::consts::ORIGIN_LABEL;
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io;

/// A deterministic, slot-stamped Snapshot name so the same slot is idempotent
/// across reconciles/replicas (`<schedule>-<YYYYmmddHHMMSS>`).
pub(super) fn scheduled_backup_name(schedule: &str, slot: DateTime<Utc>) -> String {
    format!("{schedule}-{}", slot.format("%Y%m%d%H%M%S"))
}

/// The `Snapshot` at slot name `name` in `namespace`, for the
/// fire-into-a-terminating-object guard ([`slot_fire_blocked_by_terminating`]).
/// Prefers the shared `Snapshot` reflector store when it is populated AND synced
/// (no per-fire GET); falls back to a live `get_opt` when the store is unset or
/// not yet synced (a cold cache must never be read as "no twin").
async fn slot_twin(ctx: &Context, namespace: &str, name: &str) -> Result<Option<Arc<Snapshot>>> {
    if let Some(store) = ctx.synced_snapshot_store() {
        return Ok(store.get(&ObjectRef::<Snapshot>::new(name).within(namespace)));
    }
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    Ok(api.get_opt(name).await?.map(Arc::new))
}

/// Build the `SnapshotSpec` for a scheduled backup of `policy_ref`. Pure so the
/// `defaultDeletionPolicy` inheritance (issue #238) is unit-tested without a
/// cluster.
///
/// `default_deletion_policy` is the referenced `SnapshotPolicy`'s
/// `spec.defaultDeletionPolicy`. Threading it here — rather than always emitting
/// `deletion_policy: None` — is what makes the recipe-wide default actually reach
/// the produced `Snapshot`: the mutating admission webhook only fills in its
/// origin-aware `Delete` default when this field is `None`, so a never-resolved
/// policy default silently became `Delete` regardless of what the recipe asked
/// for. `None` here preserves that safe origin-aware default exactly.
/// `on_schedule_delete` is the schedule's EFFECTIVE cascade policy
/// (`effective_on_schedule_delete(spec.deletion.as_ref())`, absent → `Retain`),
/// stamped EXPLICITLY onto every produced `Snapshot` so the deletion finalizer's
/// cascade guard reads a concrete value rather than inferring one — a schedule
/// edited to `Delete` after a run propagates to existing children via
/// [`children_needing_cascade_stamp`].
pub(super) fn scheduled_backup_spec(
    policy_ref: &PolicyRef,
    default_deletion_policy: Option<DeletionPolicy>,
    on_schedule_delete: ScheduleDeletePolicy,
    source: Option<kopiur_api::SnapshotSourceRef>,
    repository: Option<RepositoryRef>,
) -> SnapshotSpec {
    SnapshotSpec {
        // The mint-time repository pin: stamped (NORMALIZED, see `mint_cells`)
        // only for a MULTI-repository policy fan-out child (#368) — single-repo
        // children stay unpinned so their wire shape is byte-identical to
        // pre-feature CRs.
        repository,
        // Which PVC this child covers, for a `pvcSelector` expansion. `None`
        // for the ordinary single-source policy (#346).
        source,
        policy_ref: Some(policy_ref.clone()),
        tags: None,
        failure_policy: None,
        deletion_policy: default_deletion_policy,
        // Always explicit for produced Snapshots (the cascade guard's input).
        on_schedule_delete: Some(on_schedule_delete),
        pin: false,
        mover: None,
        // Scheduled backups never carry a templated description (out of
        // scope for M4 — description is per-invocation only).
        description: None,
    }
}

/// **Pure.** Whether firing a slot must be SKIPPED because a `Snapshot` with the
/// target slot name already exists AND is terminating (`deletionTimestamp` set).
/// Re-firing would force-server-side-apply INTO that terminating object, silently
/// re-adopting/re-owning a CR whose finalizer is mid-cleanup
/// (fire-into-a-terminating-object). `None` (no such CR) ⇒ fire normally; the
/// next slot re-fires with a fresh name.
pub(super) fn slot_fire_blocked_by_terminating(existing: Option<&Snapshot>) -> bool {
    existing.is_some_and(|s| s.metadata.deletion_timestamp.is_some())
}

/// **Pure.** Whether `policy` is safe to fire a scheduled `Snapshot` against —
/// it must not be mid-deletion. A `SnapshotPolicy` carrying a
/// `metadata.deletionTimestamp` is treated EXACTLY like an absent one by
/// [`policy_default_deletion_policy`]: firing into it would create a
/// `Snapshot` after the policy's own deletion-cascade finalizer
/// ([`crate::snapshot_policy::plan_policy_cascade`]) may already have LISTed
/// its children, stranding a child the cascade never accounts for.
pub(super) fn policy_usable(policy: &SnapshotPolicy) -> bool {
    policy.metadata.deletion_timestamp.is_none()
}

/// GET the target policy and return its `spec.defaultDeletionPolicy` (issue #238).
/// Honors a cross-namespace `policyRef.namespace` exactly like
/// [`policy_repo_timezone_default`], and — like it — returns an **error** rather
/// than a value on a read failure, a missing policy, or a TERMINATING policy
/// ([`policy_usable`]), so the caller skips/retries the fire instead of firing
/// with a wrong default or into a policy that is cascading its own children away.
///
/// This must NOT degrade to `None` on a transient GET failure: `None` reaches the
/// mutating webhook, which stamps the origin default `Delete`, so an apiserver blip
/// against a policy whose `defaultDeletionPolicy` is `Retain`/`Orphan` would
/// silently downgrade the produced snapshot's retention to destructive `Delete`.
/// Deferring the fire (it re-fires idempotently on the next reconcile) is strictly
/// safer than persisting the wrong retention semantics. A genuine `None` here means
/// the policy exists but sets no default — then the webhook `Delete` default is
/// correct — never "we couldn't read it."
///
/// Known residual (not eliminated here): a TOCTOU window between this check and
/// the apply in [`create_scheduled_backup`] — the policy could start terminating
/// in between, and a late-fired child dangles, bounded by `failedJobsHistoryLimit`.
pub(super) async fn policy_default_deletion_policy(
    ctx: &Context,
    policy_ref: &PolicyRef,
    schedule_ns: &str,
) -> Result<Option<DeletionPolicy>> {
    let policy_ns = policy_ref.namespace.as_deref().unwrap_or(schedule_ns);
    // Store-backed point read (#382 M2): a miss/cold store is live-confirmed
    // (`fetch_policy`), so the fail-the-fire error contract above is unchanged.
    let policy = io::fetch_policy(ctx, policy_ns, &policy_ref.name)
        .await?
        .ok_or_else(|| {
            Error::MissingDependency(format!("SnapshotPolicy {policy_ns}/{}", policy_ref.name))
        })?;
    if !policy_usable(&policy) {
        return Err(Error::MissingDependency(format!(
            "SnapshotPolicy {policy_ns}/{} is being deleted",
            policy_ref.name
        )));
    }
    Ok(policy.spec.default_deletion_policy)
}

/// Create a scheduled Snapshot CR for `policy_ref` (owner-ref to the schedule,
/// origin=scheduled). Server-side applied so re-firing the same slot converges
/// instead of erroring. `cell` carries the per-child name, source pin, and —
/// for a multi-repo fan-out child — the repository pin.
/// `default_deletion_policy` is resolved ONCE per policy by the caller
/// ([`fire_for_targets`], the audit-M10 GET hoist), not re-fetched per child.
/// **Pure.** The annotations every scheduled child carries: the slot instant
/// ([`SLOT_ANNOTATION`]) so the run-outcome fold can group the slot's fan-out
/// children, and `size` — how many children the slot minted for this policy
/// ([`SLOT_SIZE_ANNOTATION`]) — so a firing that lost some of them before they
/// finished is judged failed, not a success of the survivors (#871).
pub(crate) fn slot_annotations(
    slot: DateTime<Utc>,
    size: usize,
) -> std::collections::BTreeMap<String, String> {
    std::collections::BTreeMap::from([
        (SLOT_ANNOTATION.to_string(), slot.to_rfc3339()),
        (SLOT_SIZE_ANNOTATION.to_string(), size.to_string()),
    ])
}

/// The slot a child is minted for: its instant and how many children it
/// minted for the child's policy ([`slot_annotations`]).
#[derive(Clone, Copy, Debug)]
struct SlotStamp {
    at: DateTime<Utc>,
    size: usize,
}

/// `slot` is stamped via [`slot_annotations`] (#871).
async fn create_scheduled_backup(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
    cell: &MintCell,
    policy_ref: &PolicyRef,
    default_deletion_policy: Option<DeletionPolicy>,
    stamp: SlotStamp,
) -> Result<()> {
    let slot = stamp.at;
    let backup_name = cell.name.as_str();
    let owner = io::owner_ref_for(schedule, "SnapshotSchedule")?;
    let mut labels = std::collections::BTreeMap::new();
    labels.insert(
        ORIGIN_LABEL.to_string(),
        kopiur_api::Origin::Scheduled.label_value().to_string(),
    );
    labels.insert(
        crate::consts::SCHEDULE_LABEL.to_string(),
        schedule.name_any(),
    );
    labels.insert(
        crate::consts::CONFIG_LABEL.to_string(),
        policy_ref.name.clone(),
    );

    // The schedule's effective cascade policy, stamped explicitly onto the child.
    let on_schedule_delete = kopiur_api::snapshot_schedule::effective_on_schedule_delete(
        schedule.spec.deletion.as_ref(),
    );
    // Fire-into-a-terminating-object guard: if the target-slot Snapshot already
    // exists AND is terminating, the force server-side apply below would silently
    // re-adopt (re-own) the CR mid-cleanup. Skip this fire; the next slot re-fires
    // with a fresh name. (Prefer the reflector store; live GET fallback.)
    if slot_fire_blocked_by_terminating(slot_twin(ctx, namespace, backup_name).await?.as_deref()) {
        tracing::info!(schedule = %schedule.name_any(), backup = %backup_name, "this slot's Snapshot is still being deleted; skipping this slot");
        return Ok(());
    }

    let mut backup = Snapshot::new(
        backup_name,
        scheduled_backup_spec(
            policy_ref,
            default_deletion_policy,
            on_schedule_delete,
            cell.source.clone(),
            cell.repository.clone(),
        ),
    );
    backup.metadata = io::child_meta(backup_name, namespace, labels, Some(owner));
    backup.metadata.annotations = Some(slot_annotations(slot, stamp.size));

    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    io::apply(&api, backup_name, &backup).await?;
    ctx.metrics.inc_schedule_backup_created(schedule);
    tracing::info!(schedule = %schedule.name_any(), backup = %backup_name, policy = %policy_ref.name, deletion_policy = ?default_deletion_policy, "created scheduled Snapshot");
    Ok(())
}

/// Hard cap on one slot's members × repositories cross product. Above it the
/// slot is SKIPPED for that policy (Stalled-style condition + warning), never
/// partially minted: 400+ children per slot is a config mistake, and minting
/// them would bury the namespace in CRs and mover Jobs faster than anyone can
/// react.
pub(crate) const FANOUT_CAP: usize = 400;

/// **Pure.** The cap guard: whether crossing `members` source members with
/// `repos` repositories exceeds [`FANOUT_CAP`].
pub(crate) fn fanout_cap_exceeded(members: usize, repos: usize) -> bool {
    members.saturating_mul(repos) > FANOUT_CAP
}

/// A slot skipped by the fan-out cap, surfaced on the schedule's status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FanoutCapSkip {
    pub policy: String,
    pub members: usize,
    pub repos: usize,
}

/// What [`fire_for_targets`] did with a slot.
pub(crate) struct FireOutcome {
    /// Whether ANY target minted children whose names differ from the bare
    /// slot-stamped reconstruction (pvcSelector and/or multi-repo fan-out) —
    /// the `status.lastSchedule.snapshotRef` suppression input.
    pub fanned_out: bool,
    /// Slots skipped because members × repos exceeded [`FANOUT_CAP`].
    pub cap_skipped: Vec<FanoutCapSkip>,
}

/// **Pure.** What to do with one policy's slot, given its expanded members:
/// mint nothing (empty selector match), skip on the fan-out cap, or mint the
/// exact [`mint_cells`] cross product. Extracted so the fire loop's IO stays a
/// straight dispatch and the decision is unit-testable.
enum SlotMintPlan {
    /// The `pvcSelector` matched nothing — warn, mint nothing.
    NothingMatched,
    /// members × repos exceeds [`FANOUT_CAP`] — skip the whole slot for this
    /// policy (a partial mint would silently protect some members-on-some-repos
    /// with no record of which) and surface the condition.
    CapSkipped(FanoutCapSkip),
    /// Mint exactly these cells.
    Mint(Vec<MintCell>),
}

fn slot_mint_plan(
    policy: &SnapshotPolicy,
    policy_name: &str,
    base_name: &str,
    members: Option<Vec<kopiur_api::expand::ExpandedMember>>,
) -> SlotMintPlan {
    if members.as_ref().is_some_and(Vec::is_empty) {
        return SlotMintPlan::NothingMatched;
    }
    let member_count = members.as_ref().map_or(1, Vec::len);
    let repo_count = policy.spec.repositories.len().max(1);
    if fanout_cap_exceeded(member_count, repo_count) {
        return SlotMintPlan::CapSkipped(FanoutCapSkip {
            policy: policy_name.to_string(),
            members: member_count,
            repos: repo_count,
        });
    }
    SlotMintPlan::Mint(mint_cells(policy, base_name, members))
}

/// Fire one `Snapshot` per (resolved target policy × source member ×
/// repository) for the slot. Each single-repo Snapshot's name is
/// `<schedule>-<policy>-<slot>` for the fan-out form (so a multi-policy
/// schedule doesn't collide), or `<schedule>-<slot>` for the single `policyRef`
/// form (preserving the existing idempotent name); multi-repo children ride
/// [`mint_cells`]' naming.
pub(super) async fn fire_for_targets(
    ctx: &Context,
    schedule: &SnapshotSchedule,
    namespace: &str,
    slot: DateTime<Utc>,
) -> Result<FireOutcome> {
    // Whether ANY target policy fanned out (pvcSelector members and/or a
    // multi-repo dimension). The caller needs this because
    // `status.lastSchedule.snapshotRef` is reconstructed from the slot stamp
    // alone — under fan-out the real children are named `<base>-pvc-<slug>-<h8>`
    // (or `<base>-repo-…`), so that reconstruction would point at an object
    // that does not exist. A dangling ref is worse than none.
    let mut outcome = FireOutcome {
        fanned_out: false,
        cap_skipped: Vec::new(),
    };
    let targets = target_policy_refs(ctx, schedule, namespace).await?;
    let single = schedule.spec.policy_ref.is_some();
    let sched_name = schedule.name_any();
    for pref in &targets {
        let base_name = if single {
            scheduled_backup_name(&sched_name, slot)
        } else {
            format!("{sched_name}-{}-{}", pref.name, slot.format("%Y%m%d%H%M%S"))
        };
        // Expand `pvcSelector` sources into one child per matched PVC. A policy
        // with no selector yields `None` — mint exactly one unpinned child,
        // byte-for-byte the pre-#346 behavior.
        // Store-backed point read (#382 M2); a vanished policy maps to the
        // EXACT 404 error a bare `Api::get` used to raise here, so error
        // classification and the fire's skip/retry cadence are unchanged.
        let policy = io::fetch_policy(ctx, namespace, &pref.name)
            .await?
            .ok_or_else(|| fire_policy_not_found(&pref.name))?;
        let matched = crate::expand::match_pvcs(&ctx.client, &policy).await?;
        let members = crate::expand::expand_sources(&policy, &base_name, &matched)
            .map_err(|e| Error::Validation(e.to_string()))?;
        match slot_mint_plan(&policy, &pref.name, &base_name, members) {
            SlotMintPlan::NothingMatched => {
                outcome.fanned_out = true;
                // A selector that matched nothing is NOT an error — PVCs come
                // and go — but it is silent data loss if nobody says so, since
                // the schedule would look like it fired successfully.
                tracing::warn!(
                    schedule = %sched_name,
                    policy = %pref.name,
                    "pvcSelector matched no PersistentVolumeClaims; this slot backed up nothing"
                );
            }
            SlotMintPlan::CapSkipped(skip) => {
                tracing::warn!(
                    schedule = %sched_name,
                    policy = %pref.name,
                    members = skip.members,
                    repos = skip.repos,
                    cap = FANOUT_CAP,
                    "too many Snapshots for one slot; skipping this slot for the policy"
                );
                outcome.fanned_out = true;
                outcome.cap_skipped.push(skip);
            }
            SlotMintPlan::Mint(cells) => {
                // Inherit the recipe's defaultDeletionPolicy so the produced
                // Snapshot carries it BEFORE admission (else the webhook stamps
                // its origin default) — #238. Resolved ONCE PER POLICY (audit
                // M10: it is a per-policy fact — the old per-child GET
                // multiplied apiserver reads by the fan-out width). A read
                // failure/missing/terminating policy propagates so the fire is
                // skipped and retried, never firing with a wrong (destructive)
                // default.
                let default_deletion_policy =
                    policy_default_deletion_policy(ctx, pref, namespace).await?;
                if cells.len() != 1 || cells[0].name != base_name {
                    outcome.fanned_out = true;
                }
                let stamp = SlotStamp {
                    at: slot,
                    size: cells.len(),
                };
                for cell in &cells {
                    create_scheduled_backup(
                        ctx,
                        schedule,
                        namespace,
                        cell,
                        pref,
                        default_deletion_policy,
                        stamp,
                    )
                    .await?;
                }
            }
        }
    }
    Ok(outcome)
}

/// **Pure.** The error the fire loop raises when a targeted policy vanished
/// between `target_policy_refs` and the fire — byte-identical to the 404 a
/// bare `Api::<SnapshotPolicy>::get` used to raise there (#382 M2), so the
/// [`Error::Kube`] classification, requeue cadence, and event text are
/// preserved now that the read goes through the miss-is-live-confirmed
/// [`io::fetch_policy`] kernel (whose `None` IS a confirmed 404).
pub(super) fn fire_policy_not_found(name: &str) -> Error {
    use kube::Resource;
    use kube::core::response::{StatusDetails, StatusSummary};
    let plural = SnapshotPolicy::plural(&());
    let group = SnapshotPolicy::group(&());
    Error::Kube(kube::Error::Api(Box::new(kube::core::Status {
        status: Some(StatusSummary::Failure),
        code: 404,
        message: format!("{plural}.{group} \"{name}\" not found"),
        reason: "NotFound".to_string(),
        details: Some(StatusDetails {
            name: name.to_string(),
            group: group.into_owned(),
            kind: plural.into_owned(),
            uid: String::new(),
            causes: Vec::new(),
            retry_after_seconds: 0,
        }),
        metadata: None,
    })))
}
