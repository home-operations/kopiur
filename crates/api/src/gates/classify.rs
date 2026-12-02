//! [`classify`]: one live condition weighed against [`STRUCTURAL_GATES`].
//!
//! The kernel every front end shares — the console's gate hits and
//! `kubectl kopiur doctor` both call it — so "which row is this condition?"
//! is answered once. How the answer aggregates (all hits vs the single most
//! severe) stays with each caller; the severity of an [`GateMatch::Unregistered`]
//! hit is the tripping row's, for both.

use super::{GateScope, GateSeverity, STRUCTURAL_GATES, StructuralGate};

/// How a live condition relates to the gate registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateMatch {
    /// The condition IS this registered row: `type`, `status` AND `reason`
    /// match ([`StructuralGate::matches`]).
    Known(&'static StructuralGate),
    /// The condition's `type`+`status` trips this row's polarity
    /// ([`StructuralGate::trips`]) but its `reason` matches no row — a gate a
    /// NEWER operator grew. Still a block: the silence is the bug #359 was.
    /// Carries the (first) tripping row, whose severity it takes.
    Unregistered(&'static StructuralGate),
}

impl GateMatch {
    /// The registry row: the exact one, or the tripping one.
    pub fn row(self) -> &'static StructuralGate {
        match self {
            Self::Known(row) | Self::Unregistered(row) => row,
        }
    }

    /// The row's severity — an unregistered trip of a `Fail` row is a `Fail`
    /// (fail closed: a blocking polarity with an unknown reason still means
    /// the work is not running).
    pub fn severity(self) -> GateSeverity {
        self.row().severity
    }
}

/// Which registry row, if any, a live condition `(type, status, reason)` is,
/// among the rows `covers` admits for the kind being inspected (one of
/// [`GateScope`]'s `covers_*` methods). **Pure.**
///
/// An exact [`StructuralGate::matches`] row wins; otherwise the first row the
/// condition [`trips`](StructuralGate::trips) is an
/// [`Unregistered`](GateMatch::Unregistered) hit; otherwise `None`.
///
/// ```
/// use kopiur_api::gates::{GateMatch, GateScope, GateSeverity, classify};
///
/// let known = classify("MoverPermitted", "False", "PrivilegedMoverNotPermitted", GateScope::covers_snapshot);
/// assert!(matches!(known, Some(GateMatch::Known(_))));
/// // A reason this build has no row for still trips the polarity.
/// let newer = classify("MoverPermitted", "False", "SomethingNewer", GateScope::covers_snapshot)
///     .expect("the polarity is a gate");
/// assert!(matches!(newer, GateMatch::Unregistered(_)));
/// assert_eq!(newer.severity(), GateSeverity::Fail);
/// assert_eq!(classify("MoverPermitted", "True", "Ok", GateScope::covers_snapshot), None);
/// ```
pub fn classify(
    condition_type: &str,
    status: &str,
    reason: &str,
    covers: fn(GateScope) -> bool,
) -> Option<GateMatch> {
    let scoped = || STRUCTURAL_GATES.iter().filter(|g| covers(g.applies_to));
    if let Some(row) = scoped().find(|g| g.matches(condition_type, status, reason)) {
        return Some(GateMatch::Known(row));
    }
    scoped()
        .find(|g| g.trips(condition_type, status))
        .map(GateMatch::Unregistered)
}
