//! The shared structural-gate core (pure): weighing a live condition against
//! the [`kopiur_api::gates`] registry, and describing the hit.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::gates::{GateMatch, GateScope, GateSeverity, StructuralGate, classify};

/// A live condition weighed against the shared registry
/// ([`kopiur_api::gates::classify`]), paired with the condition itself.
#[derive(Debug)]
pub(super) enum GateHit<'c> {
    /// The condition IS a registered gate: `type`, `status` AND `reason` match
    /// a row, so its severity and meaning are known.
    Known(&'static StructuralGate, &'c Condition),
    /// The condition's `type`+`status` trips this row's polarity, but its
    /// `reason` matches no row — a gate a NEWER operator grew. Reported (naming
    /// the raw reason, with the tripping row's severity) rather than dropped:
    /// an unrecognized block is still a block, and the silence is the bug #359
    /// was about.
    Unregistered(&'static StructuralGate, &'c Condition),
}

impl GateHit<'_> {
    /// Doctor's severity policy: the row's severity, for a known row and an
    /// unregistered trip alike — the same answer the console gives (fail
    /// closed: an unknown reason on a blocking polarity means the work is not
    /// running).
    pub(super) fn severity(&self) -> GateSeverity {
        match self {
            Self::Known(row, _) | Self::Unregistered(row, _) => row.severity,
        }
    }

    /// Precedence, lower first: registered Fail, unregistered Fail-row,
    /// registered Warn, unregistered Warn-row. Exhaustive.
    pub(super) fn rank(&self) -> u8 {
        match (self, self.severity()) {
            (Self::Known(..), GateSeverity::Fail) => 0,
            (Self::Unregistered(..), GateSeverity::Fail) => 1,
            (Self::Known(..), GateSeverity::Warn) => 2,
            (Self::Unregistered(..), GateSeverity::Warn) => 3,
        }
    }
}

/// The most severe structural gate among `conditions` that applies to a kind,
/// per `covers` (one of the `GateScope::covers_*` classifiers).
///
/// Precedence, strictly, per [`GateHit::rank`]: a registered `Fail` row, then
/// an unregistered trip of a `Fail` row, then a registered `Warn` row, then an
/// unregistered trip of a `Warn` row; the first condition wins a tie.
/// Severity outranks position because `status.conditions` is an
/// arbitrarily-ordered array: without this, a `RepositoryWritable=False`
/// (Warn) listed before a `MoverPermitted=False` (Fail) would silently
/// downgrade the object's verdict.
pub(super) fn first_gate(
    conditions: &[Condition],
    covers: fn(GateScope) -> bool,
) -> Option<GateHit<'_>> {
    let mut best: Option<GateHit<'_>> = None;
    for cond in conditions {
        let Some(hit) =
            classify(&cond.type_, &cond.status, &cond.reason, covers).map(|m| match m {
                GateMatch::Known(row) => GateHit::Known(row, cond),
                GateMatch::Unregistered(row) => GateHit::Unregistered(row, cond),
            })
        else {
            continue;
        };
        if best.as_ref().is_none_or(|b| hit.rank() < b.rank()) {
            best = Some(hit);
        }
    }
    best
}

/// One line about a registered gate. The operator's condition message already
/// contains the exact fix command (`kubectl annotate namespace …`), so it is
/// quoted verbatim rather than paraphrased.
pub(super) fn describe_gate(gate: &StructuralGate, cond: &Condition) -> String {
    format!(
        "blocked on {}={} ({}): {}",
        gate.condition, gate.blocked_status, gate.reason, cond.message
    )
}

/// One line about a gate whose `reason` this build has no row for.
pub(super) fn describe_unregistered_gate(cond: &Condition) -> String {
    format!(
        "blocked on {}={} with unknown reason `{}` (the operator is newer than the \
         plugin): {}",
        cond.type_, cond.status, cond.reason, cond.message
    )
}
