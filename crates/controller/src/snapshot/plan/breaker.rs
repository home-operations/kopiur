//! The per-repository mass-deletion breaker: which deletes count toward it, its
//! state and timestamp-ack release, and the held-event / hold-message / condition
//! it projects.

use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_api::snapshot::PrunedBy;

use crate::consts::SKIP_SNAPSHOT_CLEANUP_ANNOTATION;

use super::{BreakerState, DeletionFacts, DeletionPlan, plan_deletion, pruned_by};

/// Whether this pending deletion counts toward its repository's breaker: a
/// destructive EXTERNAL delete whose plan WITHOUT the breaker is
/// `DeleteSnapshot`. Implemented by re-running [`plan_deletion`] with
/// `breaker = Allowed` — one decision function, no forked logic.
///
/// The `pruned-by` stamp is **exhaustively** classified (no catch-all), because
/// not every stamp is breaker-exempt:
///
/// - `Retention` / `FailedHistory` / `ReplicationRetention` / `ReplacedRun`
///   are OPERATOR prunes — bounded, deliberate, steady-state deletes whose rate
///   is governed elsewhere; they are exempt EVERYWHERE (retention must keep
///   working during an incident, never held).
/// - `PolicyCascade` and unstamped (`None`) are NOT exempt: they fall through to
///   the plan check. A `policy-cascade`-stamped child is quiet-retained in
///   steady state (its plan is `RetainSnapshotOnPolicyDelete`, not
///   `DeleteSnapshot`, so it still doesn't count), but under a namespace
///   teardown with `onNamespaceDelete: Delete` its plan becomes an external
///   destructive `DeleteSnapshot` ([`plan_ns_delete`](super::deletion::plan_ns_delete) → [`plan_external`](super::deletion::plan_external)) — a
///   mass deletion that only happens because a human deleted a namespace, so it
///   MUST count/hold exactly like an unstamped external child. A new
///   [`PrunedBy`] variant fails to compile until its breaker fate is decided
///   here (ADR §5.5).
pub fn counts_toward_breaker(f: DeletionFacts<'_>) -> bool {
    if !breaker_relevant(pruned_by(f.annotations)) {
        return false;
    }
    matches!(
        plan_deletion(DeletionFacts {
            breaker: BreakerState::Allowed,
            ..f
        }),
        DeletionPlan::DeleteSnapshot
    )
}

/// Whether a `pruned-by` classification is breaker-RELEVANT — a destructive
/// EXTERNAL delete that counts toward / can be held by the mass-deletion breaker
/// — as opposed to an exempt OPERATOR prune. **Exhaustive over [`PrunedBy`]** (no
/// catch-all):
///
/// - `Retention` / `FailedHistory` / `ReplicationRetention` / `ReplacedRun` /
///   `MissingCopy` → `false`: operator prunes, exempt everywhere. `ReplicationRetention` mirrors
///   `Retention` deliberately: a replication's own bounded GFS prune of its
///   copies must keep working during an incident. (Its `mirrorSource` sibling
///   mode stamps NOTHING, so a mass source-vanish classifies EXTERNAL and the
///   dest breaker holds it — that asymmetry is the ransomware guard.)
///   `ReplacedRun` is `concurrencyPolicy: Replace` cancelling this schedule's
///   own still-unfinished run so the newly-due slot can take its place: the
///   user asked for cancel-the-old, and the victim set is bounded by
///   construction (one schedule's unfinished children, at most one slot's worth
///   per fire), so holding it behind the breaker would only wedge the schedule.
///   `MissingCopy` never deletes anything: its snapshot is already gone.
/// - `None` (unstamped) / `PolicyCascade` → `true`: breaker-relevant. A
///   `PolicyCascade` member only ever reaches the destructive `DeleteSnapshot`
///   plan (and so the counting set) under an `onNamespaceDelete: Delete` namespace
///   teardown — a mass deletion a human triggered by deleting a namespace, which
///   must count/hold like any external child.
///
/// The single source of truth shared by [`counts_toward_breaker`] and the
/// [`crate::snapshot::batch::PendingMember::external`] flag, so the breaker's
/// count, its held-set, and the surfaced ack value never disagree on which
/// stamps are exempt. A new [`PrunedBy`] variant fails to compile until its
/// breaker relevance is decided here (ADR §5.5).
pub fn breaker_relevant(pruned: Option<PrunedBy>) -> bool {
    match pruned {
        Some(
            PrunedBy::Retention
            | PrunedBy::FailedHistory
            | PrunedBy::ReplicationRetention
            | PrunedBy::ReplacedRun
            | PrunedBy::MissingCopy,
        ) => false,
        None | Some(PrunedBy::PolicyCascade) => true,
    }
}

/// Clamp a parsed ack timestamp to `<= now` (clock-skew guard): a future ack
/// value must never pre-acknowledge deletions that haven't happened yet.
pub fn clamp_ack(
    ack: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    ack.map(|a| a.min(now))
}

/// Breaker verdict for one deletion. `threshold == 0` disables the breaker.
/// `ack` is the repo's allow-mass-deletion annotation parsed to UTC and
/// ALREADY CLAMPED by the caller (see [`clamp_ack`]). A deletion is
/// acknowledged iff its `deletionTimestamp <= ack`. Unacked pending count `>=
/// threshold` holds every unacked pending deletion.
pub fn breaker_state(
    unacked_pending_for_repo: usize,
    threshold: u32,
    deletion_timestamp: chrono::DateTime<chrono::Utc>,
    ack: Option<chrono::DateTime<chrono::Utc>>,
) -> BreakerState {
    if threshold == 0 {
        return BreakerState::Allowed;
    }
    if ack.is_some_and(|a| deletion_timestamp <= a) {
        return BreakerState::Allowed;
    }
    if unacked_pending_for_repo >= threshold as usize {
        BreakerState::Held
    } else {
        BreakerState::Allowed
    }
}

/// Parse + clock-skew-clamp the repository's raw `allow-mass-deletion`
/// annotation for the breaker. Returns `(clamped_ack, invalid)`:
///
/// - An absent annotation → `(None, false)`: no ack, nothing to warn about.
/// - A parseable RFC3339 value → `(Some(min(value, now)), false)`: clamped via
///   [`clamp_ack`] so a future-dated ack can't pre-approve deletions that
///   haven't happened yet.
/// - An unparseable non-empty value → `(None, true)`: the ack is IGNORED
///   (fail-safe — a malformed value never disarms the breaker) and `invalid`
///   signals the caller to publish the `InvalidMassDeletionAck` warning.
pub fn parse_mass_deletion_ack(
    raw: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> (Option<chrono::DateTime<chrono::Utc>>, bool) {
    match raw {
        None => (None, false),
        Some(v) => match chrono::DateTime::parse_from_rfc3339(v) {
            Ok(dt) => (clamp_ack(Some(dt.with_timezone(&chrono::Utc)), now), false),
            Err(_) => (None, true),
        },
    }
}

/// Whether the `SnapshotDeletionHeld` Warning event should fire this pass: only
/// on the TRANSITION into held, i.e. the `Snapshot`'s existing
/// [`DELETION_HELD_CONDITION`](crate::consts::DELETION_HELD_CONDITION) is not
/// already `True`. Sourcing `existing` from the freshly re-read conditions
/// (`live_conditions_source`) makes this a real transition detector, so a CR
/// that stays held across requeues emits exactly one event (the Recorder's own
/// aggregation is a backstop, not the primary guard).
pub fn should_emit_held_event(
    existing: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> bool {
    !existing
        .iter()
        .any(|c| c.type_ == crate::consts::DELETION_HELD_CONDITION && c.status == "True")
}

/// The exact `kubectl` command that acknowledges this repository's pending
/// mass-deletion wave, ready to copy from an event/condition message.
/// `ack_value` is the newest pending `deletionTimestamp` for the repo
/// (RFC3339): acknowledging up to it releases every currently-held deletion. The
/// verb/selector is `repository/<name>` (with `-n <ns>`) for a namespaced
/// [`RepositoryKind::Repository`] and `clusterrepository/<name>` (cluster-scoped,
/// no namespace) for a [`RepositoryKind::ClusterRepository`] — exhaustive over
/// the kind so a new repository kind forces a decision here.
pub fn mass_deletion_ack_command(repo: &RepositoryRef, ack_value: &str) -> String {
    let ann = crate::consts::ALLOW_MASS_DELETION_ANNOTATION;
    match repo.kind {
        RepositoryKind::Repository => {
            let ns = repo.namespace.as_deref().unwrap_or_default();
            format!(
                "kubectl -n {ns} annotate repository/{} {ann}=\"{ack_value}\" --overwrite",
                repo.name
            )
        }
        RepositoryKind::ClusterRepository => format!(
            "kubectl annotate clusterrepository/{} {ann}=\"{ack_value}\" --overwrite",
            repo.name
        ),
    }
}

/// The `DeletionHeld=True` condition/event message for a `Snapshot` whose
/// deletion the mass-deletion breaker is holding. Carries what/why/fix: the
/// pending count vs. threshold, the target repository, the EXACT ack command
/// (with the copy-ready value), and the per-CR `skip-snapshot-cleanup` escape
/// hatch. Pure so the surfaced ack value and command are unit-asserted.
pub fn mass_deletion_hold_message(
    repo: &RepositoryRef,
    pending: usize,
    threshold: u32,
    ack_value: &str,
) -> String {
    let kind = repo.kind.kind_str();
    format!(
        "deletion held: {pending} pending deletions for {kind} `{}` reached the threshold of \
         {threshold}, so nothing was deleted. Fix: to approve all held deletions for the \
         repository, run: {}. To remove only this Snapshot without deleting its kopia snapshot, \
         annotate it `{}: \"true\"`.",
        repo.name,
        mass_deletion_ack_command(repo, ack_value),
        SKIP_SNAPSHOT_CLEANUP_ANNOTATION,
    )
}

/// The `MassDeletionHeld` condition a `Repository`/`ClusterRepository` reconcile
/// upserts (ADR-0005 §6, mirroring `IndexBlobHealth`: non-blocking, alert-only —
/// never flips `Ready`). Pure so the counts→(status/reason/message) mapping is
/// unit-tested for both kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoMassDeletionCondition {
    /// `True` when the breaker is tripping for this repo (held), else `False`.
    pub held: bool,
    /// `ThresholdExceeded` when held, else `BelowThreshold`.
    pub reason: &'static str,
    /// Human message (counts + ack command when held).
    pub message: String,
}

/// Decide the repository's [`RepoMassDeletionCondition`] from its unacked pending
/// count and threshold. Held iff `threshold > 0 && unacked_pending >= threshold`
/// — identical to when [`breaker_state`] would hold each of those deletions.
/// `ack_value` is the newest pending `deletionTimestamp` (RFC3339), surfaced in
/// the held message's ack command; a missing one degrades to `<newest-pending>`
/// placeholder text (never happens while held — a held repo has pending members).
pub fn repo_mass_deletion_condition(
    repo: &RepositoryRef,
    unacked_pending: usize,
    threshold: u32,
    ack_value: Option<&str>,
) -> RepoMassDeletionCondition {
    if threshold > 0 && unacked_pending >= threshold as usize {
        let value = ack_value.unwrap_or("<newest-pending-deletionTimestamp>");
        RepoMassDeletionCondition {
            held: true,
            reason: crate::consts::MASS_DELETION_THRESHOLD_EXCEEDED_REASON,
            message: format!(
                "{unacked_pending} pending Snapshot deletions reached the threshold of {threshold} \
                 and are held. Fix: to approve them, run: {}.",
                mass_deletion_ack_command(repo, value)
            ),
        }
    } else {
        RepoMassDeletionCondition {
            held: false,
            reason: crate::consts::MASS_DELETION_BELOW_THRESHOLD_REASON,
            message: format!(
                "{unacked_pending} pending Snapshot deletions, below the threshold of {threshold}"
            ),
        }
    }
}
