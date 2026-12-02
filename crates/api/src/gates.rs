//! The **structural-gate registry**: the one enumeration of the condition
//! `type`/`status`/`reason` triples that mean "this object is blocked on
//! something only a human can change".
//!
//! A *structural* gate is not a transient retry. It never self-heals: the
//! reconciler parks the object (usually at `phase: Pending`) and waits for an
//! out-of-band change — a namespace opt-in annotation, a credentials `Secret`,
//! an acknowledgement timestamp. Because the phase itself stays unremarkable,
//! anything that diagnoses a cluster by phase alone reports all-green while the
//! work is wedged (issue #359: `kubectl kopiur doctor` passed all checks with a
//! `Snapshot` stuck on `MoverPermitted=False`).
//!
//! The fix is to make the gate set **shared by construction**. The controller
//! writes conditions from these rows and the CLI's `doctor` iterates the same
//! rows, so a gate added on the server side cannot be invisible to the client
//! side: there is exactly one list, in `kopiur-api`, which both depend on.
//!
//! This module is pure data + pure functions — no `kube::Client`, no `tokio` —
//! per the `api` ↔ `controller` split.

mod classify;
mod rows;

pub use classify::{GateMatch, classify};
pub use rows::*;

/// Which CR kinds a structural gate's condition is written on.
///
/// Deliberately coarse (kinds, not selectors): a gate row answers "when I look
/// at an object of THIS kind, is this condition meaningful?", which is all a
/// diagnostic needs to avoid hunting for a condition that can never appear.
///
/// ```
/// use kopiur_api::gates::GateScope;
///
/// // A privileged-mover refusal is written on both work kinds.
/// assert!(GateScope::SnapshotOrRestore.covers_snapshot());
/// assert!(GateScope::SnapshotOrRestore.covers_restore());
/// // The mass-deletion breaker's per-Snapshot hold is Snapshot-only.
/// assert!(GateScope::Snapshot.covers_snapshot());
/// assert!(!GateScope::Snapshot.covers_restore());
/// // Repository gates live on Repository/ClusterRepository.
/// assert!(GateScope::Repository.covers_repository());
/// assert!(!GateScope::Repository.covers_snapshot());
/// // A schedule-level block lives on the SnapshotSchedule itself.
/// assert!(GateScope::SnapshotSchedule.covers_snapshot_schedule());
/// assert!(!GateScope::Snapshot.covers_snapshot_schedule());
/// // A recipe-level block lives on the SnapshotPolicy itself.
/// assert!(GateScope::SnapshotPolicy.covers_snapshot_policy());
/// assert!(!GateScope::SnapshotPolicy.covers_snapshot());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GateScope {
    /// Written on both `Snapshot` and `Restore` CRs (the two "work" kinds that
    /// launch mover Jobs, and whose reconcilers share the gate).
    SnapshotOrRestore,
    /// Written on `Snapshot` CRs only.
    Snapshot,
    /// Written on `Repository` and `ClusterRepository` CRs.
    Repository,
    /// Written on `SnapshotSchedule` CRs only — the schedule itself is blocked,
    /// as opposed to any individual run being blocked.
    SnapshotSchedule,
    /// Written on `SnapshotPolicy` CRs only — the recipe itself is (partially)
    /// blocked, as opposed to any individual run being blocked.
    SnapshotPolicy,
}

impl GateScope {
    /// Whether a `Snapshot` can carry a gate of this scope. Exhaustive.
    pub fn covers_snapshot(self) -> bool {
        match self {
            Self::SnapshotOrRestore | Self::Snapshot => true,
            Self::Repository | Self::SnapshotSchedule | Self::SnapshotPolicy => false,
        }
    }

    /// Whether a `Restore` can carry a gate of this scope. Exhaustive.
    pub fn covers_restore(self) -> bool {
        match self {
            Self::SnapshotOrRestore => true,
            Self::Snapshot | Self::Repository | Self::SnapshotSchedule | Self::SnapshotPolicy => {
                false
            }
        }
    }

    /// Whether a `Repository`/`ClusterRepository` can carry a gate of this
    /// scope. Exhaustive.
    pub fn covers_repository(self) -> bool {
        match self {
            Self::Repository => true,
            Self::SnapshotOrRestore
            | Self::Snapshot
            | Self::SnapshotSchedule
            | Self::SnapshotPolicy => false,
        }
    }

    /// Whether a `SnapshotSchedule` can carry a gate of this scope. Exhaustive.
    pub fn covers_snapshot_schedule(self) -> bool {
        match self {
            Self::SnapshotSchedule => true,
            Self::SnapshotOrRestore | Self::Snapshot | Self::Repository | Self::SnapshotPolicy => {
                false
            }
        }
    }

    /// Whether a `SnapshotPolicy` can carry a gate of this scope. Exhaustive.
    pub fn covers_snapshot_policy(self) -> bool {
        match self {
            Self::SnapshotPolicy => true,
            Self::SnapshotOrRestore
            | Self::Snapshot
            | Self::Repository
            | Self::SnapshotSchedule => false,
        }
    }
}

/// How loudly a tripped gate should be reported.
///
/// `Fail` means "this will never complete until a human acts"; `Warn` means
/// "this is blocked, but the block may well be the configuration you asked
/// for" — so it must not, on its own, turn a diagnostic red.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateSeverity {
    /// Work is wedged and cannot progress without an out-of-band change.
    Fail,
    /// Work is refused, but the refusal is a plausible deliberate choice.
    Warn,
}

impl GateSeverity {
    /// Stable display string (exhaustive `match`), for CLI output and tests.
    pub fn label(self) -> &'static str {
        match self {
            Self::Fail => "Fail",
            Self::Warn => "Warn",
        }
    }
}

/// The Kubernetes condition `status` string `"True"`. Named so a gate row's
/// polarity is spelled out rather than being a bare literal at the row.
pub const CONDITION_TRUE: &str = "True";
/// The Kubernetes condition `status` string `"False"`.
pub const CONDITION_FALSE: &str = "False";

/// One human-actionable structural gate: a condition `type`, the `status` that
/// means BLOCKED, the `reason` the writer stamps, the CR kinds it appears on,
/// and how loudly to report it.
///
/// Polarity is per-row rather than implied, because kopiur has gates of both
/// shapes: `MoverPermitted=False` blocks, and so does `DeletionHeld=True`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StructuralGate {
    /// The CR kinds this gate's condition is written on.
    pub applies_to: GateScope,
    /// The condition `type` (a `consts` string, never a literal at the call site).
    pub condition: &'static str,
    /// The condition `status` that means BLOCKED — [`CONDITION_FALSE`] or
    /// [`CONDITION_TRUE`].
    pub blocked_status: &'static str,
    /// The `reason` the reconciler stamps when it writes the blocked condition.
    pub reason: &'static str,
    /// How loudly a tripped gate is reported.
    pub severity: GateSeverity,
}

impl StructuralGate {
    /// Whether a live condition **is** this gate: `type`, `status`, AND `reason`
    /// all match.
    ///
    /// This is the matcher consumers should reach for. `condition` + `status`
    /// alone do not identify a row — `CredentialsAvailable=False` is written
    /// with several different reasons and therefore has several rows — so
    /// filtering the registry on [`trips`](Self::trips) alone yields multiple
    /// hits for one live condition and double-reports it. `matches` selects exactly one row per
    /// live condition, which is the property
    /// `gate_rows_are_unique_and_internally_consistent` pins.
    ///
    /// ```
    /// use kopiur_api::gates::STRUCTURAL_GATES;
    ///
    /// // One live condition off a wedged Snapshot ⇒ exactly one registry row.
    /// let hits: Vec<_> = STRUCTURAL_GATES
    ///     .iter()
    ///     .filter(|g| g.matches("CredentialsAvailable", "False", "MissingCredentialsSecret"))
    ///     .collect();
    /// assert_eq!(hits.len(), 1);
    /// assert_eq!(hits[0].reason, "MissingCredentialsSecret");
    /// // The other reason selects the other row, never both.
    /// assert!(!hits[0].matches("CredentialsAvailable", "False", "MissingServiceAccount"));
    /// ```
    pub fn matches(&self, condition_type: &str, status: &str, reason: &str) -> bool {
        self.trips(condition_type, status) && reason == self.reason
    }

    /// The **reason-agnostic** coarse filter: whether a live condition's
    /// `type`/`status` pair is the blocked polarity of this gate's condition.
    ///
    /// The polarity comparison lives here so no consumer re-derives it (the
    /// `!= "True"` / `== "True"` mix-ups this registry exists to prevent). Use
    /// it to answer "is this condition one of the ones we gate on at all?" —
    /// notably when a live condition carries a reason NO row covers (a newer
    /// operator's reason string), where [`matches`](Self::matches) would
    /// silently report nothing. To identify WHICH row a condition is, use
    /// `matches`: `trips` can match several rows sharing a condition+polarity.
    ///
    /// ```
    /// use kopiur_api::gates::{STRUCTURAL_GATES, GateScope};
    ///
    /// let mover = STRUCTURAL_GATES
    ///     .iter()
    ///     .find(|g| g.condition == "MoverPermitted")
    ///     .expect("the privileged-mover gate is registered");
    /// assert!(mover.trips("MoverPermitted", "False"));
    /// assert!(!mover.trips("MoverPermitted", "True"));
    /// assert!(!mover.trips("Ready", "False"));
    /// assert_eq!(mover.applies_to, GateScope::SnapshotOrRestore);
    /// ```
    pub fn trips(&self, condition_type: &str, status: &str) -> bool {
        condition_type == self.condition && status == self.blocked_status
    }

    /// [`blocked_status`](Self::blocked_status) as the `bool` a condition writer
    /// passes when it writes this gate as BLOCKED — `true` for
    /// [`CONDITION_TRUE`], `false` for [`CONDITION_FALSE`].
    ///
    /// The controller's `upsert_condition` takes a `bool`, so without this every
    /// registry-driven writer would hand-translate the status string at its own
    /// call site — exactly the per-site re-derivation this registry exists to
    /// remove. Any other string reads as `false`; the
    /// `every_gate_row_is_well_formed` tripwire makes that unreachable.
    ///
    /// ```
    /// use kopiur_api::gates::STRUCTURAL_GATES;
    ///
    /// let mover = STRUCTURAL_GATES
    ///     .iter()
    ///     .find(|g| g.condition == "MoverPermitted")
    ///     .expect("registered");
    /// assert!(!mover.blocked_is_true()); // MoverPermitted=False blocks
    ///
    /// let held = STRUCTURAL_GATES
    ///     .iter()
    ///     .find(|g| g.condition == "DeletionHeld")
    ///     .expect("registered");
    /// assert!(held.blocked_is_true()); // DeletionHeld=True blocks
    /// ```
    pub fn blocked_is_true(&self) -> bool {
        self.blocked_status == CONDITION_TRUE
    }
}

#[cfg(test)]
mod tests;
