//! `spec.seed` (issue #380) outcomes: the seed failure sentinels and their
//! actionable copy, the empty-repository guard, and the [`SeedOutcome`] block a
//! seed-armed success must carry.

use serde::{Deserialize, Serialize};

// Doc-link targets only (rustdoc resolves intra-doc links in this scope).
#[cfg(doc)]
use super::{BootstrapResult, REPOSITORY_NOT_INITIALIZED_CLASS};
#[cfg(doc)]
use crate::status::FailureBlock;

/// Sentinel [`FailureBlock::kopia_error_class`] the mover writes when a seed's
/// SOURCE backend answered but holds no kopia repository at all (issue #380) —
/// a connect that classified `NotFound` with kopia's "not initialized" on
/// stderr. Almost always a mis-pointed bucket/prefix or a mirror that was never
/// written.
///
/// A sibling of [`REPOSITORY_NOT_INITIALIZED_CLASS`], and deliberately NOT a
/// [`kopiur_kopia::KopiaErrorClass`], for the same reason: the class enum
/// describes kopia's stderr, while "the seed source is not a repository" is a
/// kopiur seeding-policy outcome the controller renders as its own condition
/// reason.
pub const SEED_SOURCE_NOT_FOUND_CLASS: &str = "SeedSourceNotFound";

/// Stable, volatile-free actionable message for [`SEED_SOURCE_NOT_FOUND_CLASS`].
/// Used verbatim as a condition message, so it carries no per-attempt detail.
pub const SEED_SOURCE_NOT_FOUND_MESSAGE: &str = "spec.seed's source holds no kopia repository. Fix: point spec.seed.from at the exact \
     bucket and prefix of the repository (a RepositoryReplication mirror lives at the \
     destination's own prefix, not its parent). Retries automatically";

/// Sentinel [`FailureBlock::kopia_error_class`] for a seed source that IS a
/// kopia repository but holds zero snapshots, with `spec.seed.allowEmptySource`
/// left at its `false` default (issue #380).
///
/// Blocking `Ready` here is the point: a valid-but-empty mirror is nearly always
/// a mis-pointed source, and seeding nothing would hand back a `Ready`
/// repository with no history — the exact failure #380 exists to prevent.
pub const SEED_SOURCE_EMPTY_CLASS: &str = "SeedSourceEmpty";

/// Stable, volatile-free actionable message for [`SEED_SOURCE_EMPTY_CLASS`],
/// naming the explicit override.
pub const SEED_SOURCE_EMPTY_MESSAGE: &str = "spec.seed's source holds zero snapshots, so this repository would be Ready with no \
     history. Usually a wrong bucket/prefix or a replication that never ran. Fix: point \
     spec.seed.from at the intended mirror, or set spec.seed.allowEmptySource: true. Retries \
     automatically";

/// Sentinel [`FailureBlock::kopia_error_class`] for the case a `spec.seed` was
/// armed but the repository ends the bootstrap holding ZERO snapshots, with
/// `allowEmptySource` at its `false` default (issue #380).
///
/// This is the backstop for the one path the source-side gates cannot see. A
/// seed that dies AFTER initializing the backend — a migrate whose
/// `repository create` succeeded before the copy failed, a `sync-to` killed by
/// the Job deadline mid-copy, an OOM — leaves an initialized but empty
/// repository behind. The NEXT bootstrap's connect then SUCCEEDS, the seed
/// reports itself a documented no-op ("already initialized"), and the
/// repository would go `Ready` with no history: exactly the failure #380
/// exists to prevent, re-entered through the back door.
///
/// **Retryable under the same resume contract as [`SEED_INCOMPLETE_CLASS`]**,
/// and for the same reason: with `resume` the next bootstrap re-runs the copy
/// against the already-initialized backend instead of reporting the
/// `AlreadyInitialized` no-op, so an interrupted seed converges. Without
/// `resume` a retry would find the same initialized-and-empty repository
/// forever — so a controller that never sets it must treat this as terminal
/// rather than spin on it.
///
/// The class is kept even though `resume` makes the underlying state
/// recoverable: it is the assertion that stops a seed-armed bootstrap from
/// reporting SUCCESS over an empty repository. Refusing is what turns a silent
/// wrong answer into a visible, converging one.
pub const SEED_LEFT_EMPTY_CLASS: &str = "SeedLeftEmpty";

/// Stable, volatile-free actionable message for [`SEED_LEFT_EMPTY_CLASS`].
pub const SEED_LEFT_EMPTY_MESSAGE: &str = "spec.seed is set but this repository holds zero snapshots, usually because an earlier \
     seed attempt failed after creating it. Kopiur resumes the copy on the next bootstrap; \
     nothing at the backend should be deleted. Fix: if it recurs, raise \
     spec.seed.failurePolicy.activeDeadlineSeconds and check the bootstrap Job's pod logs, or \
     set spec.seed.allowEmptySource: true";

/// Whether a bootstrap must refuse to report success because a seed was armed
/// yet the repository ends up empty. See [`SEED_LEFT_EMPTY_CLASS`] for the
/// failure this catches. Pure.
///
/// Deliberately keyed on the OUTCOME (the repository holds nothing) rather than
/// on which seed path ran: the same refusal is correct whether the seed copied
/// nothing, was a no-op over a repository a previous attempt left behind, or
/// something else emptied it. A seed that legitimately copied an empty source
/// can only have got here with `allow_empty_source` set, which switches the
/// guard off.
pub fn seed_left_repository_empty(
    seed_armed: bool,
    allow_empty_source: bool,
    snapshot_count: i64,
) -> bool {
    seed_armed && !allow_empty_source && snapshot_count == 0
}

/// Sentinel [`FailureBlock::kopia_error_class`] for a migrate-mode seed where
/// `kopia snapshot migrate` exited 0 but the post-verify found snapshots
/// missing at the destination (issue #380).
///
/// Mandatory because kopia's per-source migration goroutines only LOG their
/// errors — a zero exit does NOT mean every snapshot arrived, so the
/// destination listing is the only honest success signal.
///
/// **Retryable, but ONLY under the resume contract.** `snapshot migrate` is
/// idempotent by `(identity, startTime)`, so a retry copies just what is still
/// missing — but a retry only *reaches* the copy if the next bootstrap runs the
/// seed again. By the time this fires the local repository EXISTS, so the next
/// connect succeeds and, without [`crate::workspec::SeedOpSpec::resume`], the
/// seed would report the `AlreadyInitialized` no-op and the repository would go
/// `Ready` carrying exactly the incomplete history this failure just refused.
///
/// The contract, therefore: **a controller that never sets `resume` must not
/// treat this class as retryable.** The controller stamps a durable
/// seed-attempt marker before creating a seeding Job and passes `resume: true`
/// while that marker exists and `status.seed.seededAt` does not (issue #380
/// stage C3). The marker is also the second lock — it is what keeps an
/// interrupted seed from being mistaken for an ordinary adoption.
pub const SEED_INCOMPLETE_CLASS: &str = "SeedIncomplete";

/// The outcome of a seed that ran (or was skipped as already-initialized),
/// carried on [`BootstrapResult::seed`].
///
/// **Presence is the controller's mover-skew guard** (issue #380): when the work
/// spec armed a seed, a successful result WITHOUT this block means the mover
/// image is old enough to have silently dropped the unknown `seed` field, fallen
/// into the create fallback, and initialized an EMPTY repository. Because this
/// block is mover-authored, its presence is proof the running image understood
/// the request — so every seed-armed success path must emit one, including the
/// no-op [`SeedOutcome::already_initialized`] case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedOutcome {
    /// Which copy mechanism the work spec selected. Set even when no copy ran.
    pub mode: crate::workspec::SeedModeSpec,
    /// The source rendering the controller pinned on the work spec, echoed back
    /// verbatim for `status.seed.source` (see
    /// [`crate::workspec::SeedOpSpec::source_description`] for why the mover
    /// does not re-derive it).
    pub source: String,
    /// `false` when the repository was ALREADY initialized and the seed was a
    /// documented no-op — the controller then reports `Seeded=True` with reason
    /// `AlreadyInitialized` rather than `Seeded`, and leaves `status.seed`
    /// counts unset.
    #[serde(default)]
    pub performed: bool,
    /// Snapshots observed at the SOURCE when the seed ran. `None` on the
    /// already-initialized no-op (nothing was opened). Zero is only ever
    /// recorded when `allowEmptySource` permitted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_count: Option<i64>,
    /// Snapshots PRESENT at this repository after the copy — migrate mode only.
    /// A blob copy moves storage, not manifests, so it leaves this unset and the
    /// controller reports the post-seed catalog listing instead.
    ///
    /// **Cumulative, not per-run.** On a first seed the repository was empty
    /// beforehand, so "present now" and "copied by this run" are the same
    /// number. On a RESUME
    /// ([`crate::workspec::SeedOpSpec::resume`]) it includes what the
    /// interrupted attempt had already moved. Chosen deliberately: the question
    /// `status.seed.snapshotsCopied` should answer is "how much of the source is
    /// here now", which stays meaningful across however many attempts a recovery
    /// took — a per-run delta would report a small number on the very run that
    /// finished the job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots_copied: Option<i64>,
    /// How many of them lack files kopia could not read from the source. Migrate
    /// mode only, and unset when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damaged_copies: Option<i64>,
}

impl SeedOutcome {
    /// The no-op outcome: a seed was armed, but the initial connect SUCCEEDED,
    /// so the repository was already initialized and nothing was copied.
    /// Emitted rather than omitted so the controller's mover-skew guard sees an
    /// acknowledgment — see the type docs.
    pub fn already_initialized(mode: crate::workspec::SeedModeSpec, source: String) -> Self {
        SeedOutcome {
            mode,
            source,
            performed: false,
            snapshot_count: None,
            snapshots_copied: None,
            damaged_copies: None,
        }
    }

    /// Record how many copies are damaged; zero leaves it unset.
    pub fn with_damaged_copies(mut self, count: usize) -> Self {
        self.damaged_copies = (count > 0).then_some(count as i64);
        self
    }

    /// The outcome of a seed that actually copied data.
    pub fn performed(
        mode: crate::workspec::SeedModeSpec,
        source: String,
        snapshot_count: i64,
        snapshots_copied: Option<i64>,
    ) -> Self {
        SeedOutcome {
            mode,
            source,
            performed: true,
            snapshot_count: Some(snapshot_count),
            snapshots_copied,
            damaged_copies: None,
        }
    }
}
