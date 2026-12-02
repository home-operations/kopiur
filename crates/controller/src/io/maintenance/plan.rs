//! Pure decisions for the operator-managed `Maintenance`: what to DO
//! ([`MaintenanceAction`]), what was OBSERVED ([`MaintenanceCoverage`]), and the
//! `MaintenanceConfigured` condition the observation projects to.

use crate::consts::{
    MAINTENANCE_APPLY_FAILED_REASON, MAINTENANCE_CONFIGURED_REASON, MAINTENANCE_DISABLED_REASON,
    MAINTENANCE_NAMESPACE_UNRESOLVED_REASON,
};

/// What the reconciler should do with the operator-managed `Maintenance` for a
/// repository, given the inputs. A closed enum matched exhaustively so a new
/// state can't slip past a reconcile branch (ADR §5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceAction {
    /// Create or converge the operator-managed `Maintenance`.
    Manage,
    /// Remove the operator-managed `Maintenance` (it exists but is no longer wanted).
    Unmanage,
    /// Nothing to do (not wanted, and none is managed).
    Leave,
    /// Wanted, but the (cluster-repo) placement namespace is unresolved.
    Unresolved,
}

/// What [`ensure_maintenance`](super::ensure_maintenance) actually OBSERVED this pass, as a
/// closed set — the input to the `MaintenanceConfigured` condition. Separate from
/// [`MaintenanceAction`] (what the operator decided to DO) because the two disagree exactly
/// where #231 bit: the operator intends to `Manage`, its apply fails, and the repo ends up
/// not covered — which the old boolean `covered` flag lumped in with a deliberate opt-out
/// and reported as "maintenance is disabled (spec.maintenance.enabled: false)", a claim
/// that was simply false. Every not-covered state now says why it is not covered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaintenanceCoverage {
    /// Wanted, but the (cluster-repo) placement namespace is unresolved.
    Unresolved,
    /// An externally-authored `Maintenance` references the repo.
    CoveredByForeign,
    /// The operator's own managed `Maintenance` is applied and covers the repo.
    CoveredByManaged,
    /// A deliberate opt-out: `spec.maintenance.enabled: false` and nothing else covers it.
    DisabledBySpec,
    /// Maintenance is ENABLED, nothing covers the repository, and the operator could not
    /// apply its managed `Maintenance`.
    ///
    /// The apply error is deliberately NOT carried into the condition message: this runs on
    /// every reconcile, and the hot-loop guard that suppresses an unchanged condition is a
    /// byte comparison — an error string that varies between attempts (a `Conflict` naming a
    /// resourceVersion, an API detail that moves) would defeat it and spin status writes and
    /// Events at full speed. The verbatim error goes to the operator log instead, where it
    /// costs nothing to vary.
    ApplyFailed {
        /// Namespace the managed `Maintenance` was to be applied in.
        namespace: String,
    },
}

/// The `MaintenanceConfigured` condition for an observed [`MaintenanceCoverage`]:
/// `(status, reason, message, warn)`. Pure + exhaustive, so every coverage state — and in
/// particular every NOT-covered state — carries a reason and a message that are true of it
/// (#231). `warn` marks the states that also deserve a Warning Event.
pub fn maintenance_condition(
    coverage: &MaintenanceCoverage,
    metric_kind: &str,
    name: &str,
) -> (bool, &'static str, String, bool) {
    match coverage {
        MaintenanceCoverage::Unresolved => (
            false,
            MAINTENANCE_NAMESPACE_UNRESOLVED_REASON,
            format!(
                "no namespace for the managed Maintenance of {metric_kind} {name}. Fix: set \
                 spec.maintenance.namespace, or the operator's KOPIUR_NAMESPACE"
            ),
            true,
        ),
        MaintenanceCoverage::CoveredByForeign => (
            true,
            MAINTENANCE_CONFIGURED_REASON,
            format!("a user-created Maintenance covers {metric_kind} {name}"),
            false,
        ),
        MaintenanceCoverage::CoveredByManaged => (
            true,
            MAINTENANCE_CONFIGURED_REASON,
            format!("the operator manages a Maintenance for {metric_kind} {name}"),
            false,
        ),
        MaintenanceCoverage::DisabledBySpec => (
            false,
            MAINTENANCE_DISABLED_REASON,
            format!(
                "maintenance is disabled for {metric_kind} {name} (spec.maintenance.enabled: \
                 false) and no Maintenance covers it; storage will not be reclaimed"
            ),
            false,
        ),
        MaintenanceCoverage::ApplyFailed { namespace } => (
            false,
            MAINTENANCE_APPLY_FAILED_REASON,
            format!(
                "maintenance is enabled for {metric_kind} {name}, but the operator could not \
                 create its Maintenance in namespace {namespace} (retried every reconcile; error \
                 in the operator log). Fix: check the namespace exists and the operator has RBAC \
                 to write Maintenance there"
            ),
            true,
        ),
    }
}

/// Pure decision for the managed `Maintenance` (the design matrix in the plan):
/// the operator manages its own only when `enabled` AND no `foreign`
/// (user-authored) `Maintenance` already covers the repo. When it shouldn't,
/// any previously-`managed` one is removed. A wanted-but-unplaceable cluster repo
/// is `Unresolved`.
pub fn maintenance_action(
    enabled: bool,
    foreign: bool,
    managed_exists: bool,
    placement_resolved: bool,
) -> MaintenanceAction {
    if enabled && !foreign {
        if placement_resolved {
            MaintenanceAction::Manage
        } else {
            MaintenanceAction::Unresolved
        }
    } else if managed_exists {
        MaintenanceAction::Unmanage
    } else {
        MaintenanceAction::Leave
    }
}

/// Coverage when the operator is NOT managing a `Maintenance` of its own (the `Unmanage` /
/// `Leave` arms). A foreign `Maintenance` still covers the repo; otherwise the only way to
/// reach these arms is `enabled == false` (`maintenance_action` routes an enabled,
/// un-covered repo to `Manage`/`Unresolved`), so "disabled by spec" is provably true here
/// rather than a catch-all guess (#231).
pub(super) fn coverage_without_managed(foreign: bool) -> MaintenanceCoverage {
    if foreign {
        MaintenanceCoverage::CoveredByForeign
    } else {
        MaintenanceCoverage::DisabledBySpec
    }
}
