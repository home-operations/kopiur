//! Holding a restore before launch: the repository-readiness / suspension hold
//! and the `waitTimeout` window (its anchor, the pause that shifts it while the
//! repository is unavailable, and the park report a waiting restore carries).

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

use kopiur_api::{Restore, RestoreClaimPhase, RestoreClaimStatus, RestorePhase};

use super::{ClaimReason, restore_with_conditions};

/// Whether a `Restore` in `phase` has NOT yet launched its mover Job — the set the
/// repository-readiness gate may hold in `Pending` (mirrors the Snapshot
/// reconciler's ordering, where a Job that already exists is tracked to terminal
/// and never re-gated). `Restoring` means a Job is (or moments ago was) live and
/// its outcome must be observed; `Completed`/`Failed` are settled (a populator's
/// non-terminal `Completed` heartbeat must not be flipped back to `Pending` by the
/// gate). Pure + exhaustive over [`RestorePhase`], so a new phase must decide its
/// gate membership before it compiles.
pub(in crate::restore) fn restore_awaiting_launch(phase: Option<&RestorePhase>) -> bool {
    match phase {
        None | Some(RestorePhase::Pending | RestorePhase::Resolving) => true,
        Some(RestorePhase::Restoring | RestorePhase::Completed | RestorePhase::Failed) => false,
        // Never re-gate a phase this build cannot place in the lifecycle: a
        // newer operator may already have a Job in flight, and flipping the
        // object back to `Pending` would fight it.
        Some(RestorePhase::Unknown(_)) => false,
    }
}

/// Message for a restore held in `Pending` because its repository is not `Ready`
/// (backend unreachable). Mirrors the Snapshot reconciler's
/// `repository_not_ready_message` wording (that helper is module-private to
/// `snapshot` and backup-worded, so the restore carries its own). Pure so the
/// text is unit-asserted.
pub(in crate::restore) fn repository_not_ready_restore_message(repo_name: &str) -> String {
    format!(
        "waiting for repository `{repo_name}` to be `Ready` (backend unreachable); the restore \
         starts once it reconnects."
    )
}

/// **Pure.** What holds a not-yet-launched restore behind its repository's
/// availability (#689): `None` = proceed; `Some((reason, message))` = park the
/// restore `Pending` under that reason. Exhaustive over
/// [`crate::io::RepositoryAvailability`] — a suspended repository parks the
/// restore under its own `RepositorySuspended` reason (never the not-Ready
/// wording), and, exactly like a not-Ready park, does NOT open the
/// `waitTimeout` window: time spent suspended never fails a restore.
pub(in crate::restore) fn repository_restore_hold(
    availability: crate::io::RepositoryAvailability,
    rref: &kopiur_api::common::RepositoryRef,
    base_ns: &str,
) -> Option<(&'static str, String)> {
    match availability {
        crate::io::RepositoryAvailability::Available => None,
        crate::io::RepositoryAvailability::NotReady => Some((
            ClaimReason::RepositoryNotReady.as_str(),
            repository_not_ready_restore_message(&rref.name),
        )),
        crate::io::RepositoryAvailability::Suspended => Some((
            ClaimReason::RepositorySuspended.as_str(),
            crate::io::repository_suspended_message(rref, base_ns),
        )),
    }
}

/// The `Restore` the rest of a reconcile pass must build on: the one the
/// reconcile was handed, or — when the readiness gate cleared a stale
/// `ReferentAvailable=False` — an owned copy carrying the cleared conditions.
///
/// A hand-written two-variant carrier rather than `Cow<'a, Restore>`, for one
/// concrete reason: `Restore` is a large struct, so a `Cow` stores the owned
/// variant INLINE and every value of the enum carrying it (here
/// [`crate::restore::RepositoryGate`], whose other variants are one `Action` each) grows
/// to that size — `clippy::large_enum_variant`, denied workspace-wide. Boxing
/// the whole `Cow` (clippy's suggestion) would allocate on the borrowed path
/// too, which is the overwhelmingly common one and must stay free. Boxing only
/// [`Self::Cleared`] keeps the carrier pointer-sized in both arms: the unchanged
/// path is still a bare borrow with no clone and no allocation, and the cleared
/// path pays one `Box` on top of a `Restore` clone it was already making.
///
/// [`Self::get`] is an exhaustive `match`, so a third carrier shape would have
/// to say which object the pass continues with.
#[derive(Debug)]
pub(in crate::restore) enum CarriedRestore<'a> {
    /// Nothing was cleared: the reconcile's own `Restore`, borrowed.
    Unchanged(&'a Restore),
    /// The gate already wrote status this pass — it cleared a stale gate
    /// condition, or paused/resumed the `waitTimeout` window
    /// ([`wait_pause_patch`]): this copy mirrors that patch, and is what every
    /// later writer must rebuild from.
    Cleared(Box<Restore>),
}

impl CarriedRestore<'_> {
    /// The `Restore` to continue the pass with. Exhaustive.
    pub(in crate::restore) fn get(&self) -> &Restore {
        match self {
            Self::Unchanged(restore) => restore,
            Self::Cleared(restore) => restore,
        }
    }
}

impl<'a> CarriedRestore<'a> {
    /// This carrier with the conditions [`cleared_referent_conditions`](super::cleared_referent_conditions)
    /// produced substituted — itself unchanged (borrowed stays borrowed: the
    /// overwhelmingly common path pays no clone) when nothing was cleared, an
    /// owned copy carrying them when something was. Pure and TOTAL.
    ///
    /// The single construction site for the readiness gate's proceed payload,
    /// so the "cleared but continued from the stale copy" combination — the one
    /// that starts the alternating-write loop described on
    /// [`restore_with_conditions`] — has no place to be written. Composes with
    /// a carrier that is ALREADY owned (the wait-pause bookkeeping wrote
    /// first), so neither write is dropped. Both arms are unit-asserted.
    pub(in crate::restore) fn with_conditions(
        self,
        cleared: Option<&[Condition]>,
    ) -> CarriedRestore<'a> {
        match cleared {
            None => self,
            Some(conditions) => CarriedRestore::Cleared(Box::new(restore_with_conditions(
                self.get(),
                conditions.to_vec(),
            ))),
        }
    }
}

/// Where the `waitTimeout` window is anchored: `status.waitStartedAt` once
/// [`crate::restore::ensure_wait_anchor`] has stamped it, else `created_epoch`.
///
/// The window opens when the restore can first actually PROCEED — its repository is
/// `Ready` and, for a `target.populator`, a PVC already claims it — not when the
/// Restore object happened to be created (#380). A standing GitOps `Restore` applied
/// long before its repository comes up (or long before anything claims it) would
/// otherwise spend the whole window parked on the readiness gate, and a `fromPolicy`
/// source — which defaults to `onMissingSnapshot: Continue` — would provision an EMPTY
/// volume on the very first pass that reaches resolution, exactly what `waitTimeout`
/// was configured to prevent.
///
/// The stamp can never SHORTEN the window below the creation-anchored one
/// (`created_epoch.max(..)`), so an anchor edited backwards by hand is inert: this
/// change is one-directional, windows only ever extend. Pure — the stamping (and the
/// "not open yet" case, which anchors at `now` rather than at creation) lives in
/// [`crate::restore::ensure_wait_anchor`].
pub(in crate::restore) fn effective_wait_anchor(restore: &Restore, created_epoch: i64) -> i64 {
    restore
        .status
        .as_ref()
        .and_then(|s| s.wait_started_at.as_deref())
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .map_or(created_epoch, |at| created_epoch.max(at.timestamp()))
}

/// Whether a claim record still waits on its FIRST mover launch — the set a
/// suspended repository holds per claim (PR #706 review). Pure + exhaustive
/// over [`RestoreClaimPhase`].
///
/// The Restore-level gate ([`restore_awaiting_launch`]) cannot see a sibling
/// claim: once any claim launched, the populator's aggregate phase is
/// `Restoring`/`Completed` and the gate is skipped, so this per-claim answer is
/// what keeps a NEW claimant from launching against a paused repository. A
/// claim with a Job (in flight or done) is never held — existing work runs to
/// terminal — and neither is a claim past its mover: the deploy-or-restore
/// empty prime and the volume handover touch no repository.
pub(in crate::restore) fn claim_awaiting_launch(prev: Option<&RestoreClaimStatus>) -> bool {
    let Some(prev) = prev else {
        return true;
    };
    if prev.job.is_some() {
        return false;
    }
    match prev.phase.as_ref() {
        None | Some(RestoreClaimPhase::Pending) => true,
        Some(
            RestoreClaimPhase::Populating
            | RestoreClaimPhase::Rebinding
            | RestoreClaimPhase::Populated
            | RestoreClaimPhase::AlreadyBound
            | RestoreClaimPhase::Failed,
        ) => false,
        // Never re-gate a phase this build cannot place: a newer operator may
        // already be past the launch.
        Some(RestoreClaimPhase::Unknown(_)) => false,
    }
}

/// What a populator pass holds its unlaunched claims behind: the repository is
/// suspended, or it is not `Ready`. Exhaustive: match it without a `_` arm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::restore) enum RepositoryHold {
    /// `spec.suspend: true` on the repository: a deliberate pause.
    Suspended {
        /// The repository the claim restores from.
        rref: kopiur_api::common::RepositoryRef,
        /// The namespace a namespaced `Repository` ref resolves in.
        base_ns: String,
    },
    /// The repository is not `Ready` (its backend is unreachable).
    NotReady {
        /// The repository the claim restores from.
        rref: kopiur_api::common::RepositoryRef,
        /// The namespace a namespaced `Repository` ref resolves in.
        base_ns: String,
    },
}

/// The parked reason + message for ONE populator claim held behind its
/// repository. Pure, exhaustive over [`RepositoryHold`].
pub(in crate::restore) fn claim_repository_hold(
    hold: &RepositoryHold,
    claim: &str,
) -> (ClaimReason, String) {
    match hold {
        RepositoryHold::Suspended { rref, base_ns } => (
            ClaimReason::RepositorySuspended,
            format!(
                "populator: claiming PVC `{claim}` waits to start: {}",
                crate::io::repository_suspended_message(rref, base_ns)
            ),
        ),
        RepositoryHold::NotReady { rref, base_ns: _ } => (
            ClaimReason::RepositoryNotReady,
            format!(
                "populator: claiming PVC `{claim}` waits to start: {}",
                repository_not_ready_restore_message(&rref.name)
            ),
        ),
    }
}

/// Whether `status` holds a `waitTimeout` window a suspension would spend: the
/// Restore-level anchor, or an unlaunched, unsettled claim's anchor.
fn has_pausable_window(status: &kopiur_api::RestoreStatus) -> bool {
    status.wait_started_at.is_some()
        || status
            .claims
            .values()
            .any(|c| c.wait_started_at.is_some() && claim_awaiting_launch(Some(c)))
}

/// `anchor` moved forward by `by_secs`, as RFC3339 — `None` when the stored
/// anchor does not parse (it is then left for its reader to fall back on).
fn shifted_anchor(anchor: &str, by_secs: i64) -> Option<String> {
    let at = chrono::DateTime::parse_from_rfc3339(anchor).ok()?;
    Some((at + chrono::Duration::seconds(by_secs)).to_rfc3339())
}

/// **Pure.** The status merge patch that keeps a repository SUSPENSION from
/// spending an open `waitTimeout` window (PR #706 review), or `None` when there
/// is nothing to write.
///
/// The window is an absolute deadline anchored at `waitStartedAt`, and the
/// repository gate parks a waiting restore while its repository is suspended —
/// so without this a pause longer than the remaining window made the first
/// pass after the unsuspend apply `onMissingSnapshot` at once (for `fromPolicy`,
/// `Continue`: an empty volume). Two transitions:
///
/// - `suspended`, an open window, no pause recorded ⇒ stamp `waitPausedAt: now`.
///   Written once; every later suspended pass returns `None` (byte-stable).
/// - not `suspended`, a pause recorded ⇒ move the Restore-level anchor and
///   every unlaunched claim's anchor forward by `now - waitPausedAt`, and clear
///   the stamp. A claim whose Job already launched keeps the deadline it was
///   dispatched with; a settled claim is untouched.
///
/// Only a VERIFIED suspension pauses: the caller passes `suspended` only for an
/// `Available`/`Suspended` answer, so a not-Ready repository keeps the
/// pre-existing semantics.
pub(in crate::restore) fn wait_pause_patch(
    status: Option<&kopiur_api::RestoreStatus>,
    suspended: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<serde_json::Value> {
    let status = status?;
    match (suspended, status.wait_paused_at.as_deref()) {
        (true, None) => has_pausable_window(status)
            .then(|| serde_json::json!({ "waitPausedAt": now.to_rfc3339() })),
        (true, Some(_)) | (false, None) => None,
        (false, Some(paused)) => {
            let mut patch = serde_json::json!({ "waitPausedAt": null });
            let Ok(paused) = chrono::DateTime::parse_from_rfc3339(paused) else {
                return Some(patch);
            };
            let by = (now.timestamp() - paused.timestamp()).max(0);
            if let Some(top) = status
                .wait_started_at
                .as_deref()
                .and_then(|a| shifted_anchor(a, by))
            {
                patch["waitStartedAt"] = serde_json::Value::String(top);
            }
            let claims: serde_json::Map<String, serde_json::Value> = status
                .claims
                .iter()
                .filter(|(_, c)| claim_awaiting_launch(Some(c)))
                .filter_map(|(name, c)| {
                    let moved = shifted_anchor(c.wait_started_at.as_deref()?, by)?;
                    Some((name.clone(), serde_json::json!({ "waitStartedAt": moved })))
                })
                .collect();
            if !claims.is_empty() {
                patch["claims"] = serde_json::Value::Object(claims);
            }
            Some(patch)
        }
    }
}

/// Where a Restore's `waitTimeout` window stands on this pass — the return of
/// [`crate::restore::ensure_wait_anchor`], carried to the one place that parks on it. Closed so the
/// "not open yet" state can never be silently reported as an ordinary snapshot wait: the
/// two park with different messages AND different cadences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitWindow {
    /// Open, anchored at this epoch — `status.waitStartedAt` once stamped, else the
    /// Restore's creation (which is also what an unconfigured window reads, where nothing
    /// measures the anchor at all).
    Open(i64),
    /// Not opened: a `target.populator` with no PVC claiming it cannot proceed, so its
    /// window has not started. Anchored at `now`, so the full window always remains.
    AwaitingClaim(i64),
}

impl WaitWindow {
    /// The epoch this pass measures `waitTimeout` from.
    pub fn anchor(self) -> i64 {
        match self {
            Self::Open(at) | Self::AwaitingClaim(at) => at,
        }
    }
}

/// How to park a restore that is still inside (or has not yet started) its wait: the
/// condition `reason`, the actionable message, and the requeue cadence in seconds.
///
/// Exhaustive over [`WaitWindow`] because the two states are NOT interchangeable. An
/// unclaimed populator is the state that most often reaches here — resolution runs while a
/// populator is `AwaitingClaim` — and reporting it as an ordinary snapshot wait would point
/// the user at `status.waitStartedAt`, which is deliberately absent until a claim appears.
/// It also never resolves on its own, so it takes the awaiting-claim cadence (30s) rather
/// than the wait cadence (≤15s, and never past the deadline). Pure.
pub(in crate::restore) fn wait_park_report(
    window: WaitWindow,
    wait_timeout: Option<&str>,
    remaining: u64,
) -> (&'static str, String, u64) {
    match window {
        WaitWindow::Open(_) => (
            crate::consts::WAITING_FOR_SNAPSHOT_REASON,
            format!(
                "no snapshot matched the restore source yet; waiting up to waitTimeout \
                 ({}) from status.waitStartedAt before applying onMissingSnapshot",
                wait_timeout.unwrap_or_default()
            ),
            remaining.clamp(1, 15),
        ),
        WaitWindow::AwaitingClaim(_) => (
            crate::consts::AWAITING_PVC_DATA_SOURCE_REF_REASON,
            "populator: no PVC references this Restore in spec.dataSourceRef yet, so the \
             waitTimeout clock has not started. Fix: Create the claiming PVC."
                .to_string(),
            30,
        ),
    }
}

/// The absolute instant (RFC3339) the `waitTimeout` window closes, given the anchor
/// [`effective_wait_anchor`] resolved — `None` when no (parseable) window is
/// configured. This is what the mover polls against, so an in-Job wait is stable
/// across pod retries and matches the controller-side wait exactly. Pure.
pub(in crate::restore) fn wait_deadline_rfc3339(
    anchor_epoch: i64,
    wait_timeout: Option<&str>,
) -> Option<String> {
    let timeout = crate::snapshot_schedule::parse_go_duration(wait_timeout?)?;
    let secs = i64::try_from(timeout.as_secs()).ok()?;
    chrono::DateTime::from_timestamp(anchor_epoch.checked_add(secs)?, 0).map(|t| t.to_rfc3339())
}

/// Seconds left in the `waitTimeout` window that opened at `anchor_epoch` (see
/// [`effective_wait_anchor`]), or `None` when no (parseable) window is configured or it
/// has elapsed. Pure, clock-free — unit-tested without a cluster.
pub fn wait_remaining_secs(
    anchor_epoch: i64,
    wait_timeout: Option<&str>,
    now_epoch: i64,
) -> Option<u64> {
    let timeout = crate::snapshot_schedule::parse_go_duration(wait_timeout?)?;
    let deadline = anchor_epoch.saturating_add(timeout.as_secs().try_into().ok()?);
    (now_epoch < deadline).then(|| (deadline - now_epoch) as u64)
}

/// The `waitTimeout` window for ONE claim (#443).
///
/// Per-claim, and PER CLAIM ONLY (review wave 2, finding 4): claimants appear at
/// different times, so a sibling created an hour after the first must get its
/// own full window, not the remains of the first one's. Anchored at the claim
/// record's `waitStartedAt` once stamped; otherwise at `now` — this pass is the
/// first on which the claim could proceed, and the caller stamps that instant
/// into the record in the same pass.
///
/// The Restore-level `status.waitStartedAt` is deliberately NOT consulted. It
/// was a fallback for "an upgrade mid-wait must not restart the window", but it
/// also made every LATER sibling's first pass measure `waitTimeout` from the
/// first claimant's anchor — and the missing-snapshot decision is pinned on
/// that very pass, so a claim that appeared after the window had spent was
/// provisioned EMPTY on sight. The top-level anchor is the DirectTarget's, and
/// the populator path no longer stamps it.
///
/// Always [`WaitWindow::Open`]: a claim record exists only because a PVC claims
/// the populator, which is exactly the condition
/// [`WaitWindow::AwaitingClaim`] describes the absence of. That state stays the
/// Restore-level one, for zero claims. Pure.
pub fn claim_wait_window(record: Option<&RestoreClaimStatus>, now_epoch: i64) -> WaitWindow {
    let anchor = record
        .and_then(|r| r.wait_started_at.as_deref())
        .and_then(|at| {
            chrono::DateTime::parse_from_rfc3339(at)
                .ok()
                .map(|t| t.timestamp())
        })
        .unwrap_or(now_epoch);
    WaitWindow::Open(anchor)
}
