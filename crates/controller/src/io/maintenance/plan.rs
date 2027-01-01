//! Pure decisions for the operator-managed `Maintenance`: what to DO
//! ([`MaintenanceAction`]), what was OBSERVED ([`MaintenanceCoverage`]), and the
//! `MaintenanceConfigured` condition the observation projects to.

use kopiur_api::backend::BackendRef;
use kopiur_api::consts::MAINTENANCE_MANAGED_BY_SERVER_REASON;
use kopiur_api::repository::AnyRepository;

use crate::consts::{
    MAINTENANCE_APPLY_FAILED_REASON, MAINTENANCE_CONFIGURED_REASON, MAINTENANCE_DISABLED_REASON,
    MAINTENANCE_NAMESPACE_UNRESOLVED_REASON,
};

/// Who runs a repository's maintenance, as far as its own spec says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceRunner {
    /// The operator, unless somebody wrote a `Maintenance` for it.
    Operator,
    /// Nobody: `spec.maintenance.enabled: false`. A hand-written `Maintenance` still
    /// counts.
    NotOperator,
    /// Whoever runs the kopia server in front of the storage. No `Maintenance` can do
    /// anything there, a hand-written one included.
    Server,
}

impl MaintenanceRunner {
    /// Exhaustive over how `repo` is reached. A spec that does not say is parked long
    /// before anybody asks this, and is never read as a server.
    pub fn of(repo: AnyRepository<'_>) -> Self {
        match (repo.spec_backend().split(), repo.maintenance_enabled()) {
            (BackendRef::Server(_), _) => Self::Server,
            (BackendRef::Direct(_), true) => Self::Operator,
            (BackendRef::Direct(_), false) => Self::NotOperator,
        }
    }
}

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
    /// The repository is behind a kopia server, so whoever runs that server runs its
    /// maintenance, or nobody does. It cannot be seen from here.
    ManagedByServer,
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
        MaintenanceCoverage::ManagedByServer => (
            false,
            MAINTENANCE_MANAGED_BY_SERVER_REASON,
            format!(
                "{metric_kind} {name} is behind a kopia server, which has to run its \
                 maintenance itself; kopiur runs none and cannot see whether the server does. \
                 `kopia maintenance info` on the server shows it"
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
/// is `Unresolved`. Behind a kopia server nothing is managed, whatever else is there.
pub fn maintenance_action(
    runner: MaintenanceRunner,
    foreign: bool,
    managed_exists: bool,
    placement_resolved: bool,
) -> MaintenanceAction {
    let wanted = match runner {
        MaintenanceRunner::Operator => !foreign,
        MaintenanceRunner::NotOperator | MaintenanceRunner::Server => false,
    };
    match (wanted, placement_resolved, managed_exists) {
        (true, true, _) => MaintenanceAction::Manage,
        (true, false, _) => MaintenanceAction::Unresolved,
        (false, _, true) => MaintenanceAction::Unmanage,
        (false, _, false) => MaintenanceAction::Leave,
    }
}

/// Coverage when the operator is NOT managing a `Maintenance` of its own (the `Unmanage` /
/// `Leave` arms). A foreign `Maintenance` still covers a repository on direct storage;
/// otherwise the only way to reach these arms there is a spec that turned maintenance off
/// (`maintenance_action` routes an enabled, un-covered repo to `Manage`/`Unresolved`), so
/// "disabled by spec" is provably true here rather than a catch-all guess (#231).
pub(super) fn coverage_without_managed(
    runner: MaintenanceRunner,
    foreign: bool,
) -> MaintenanceCoverage {
    match (runner, foreign) {
        (MaintenanceRunner::Server, _) => MaintenanceCoverage::ManagedByServer,
        (MaintenanceRunner::Operator | MaintenanceRunner::NotOperator, true) => {
            MaintenanceCoverage::CoveredByForeign
        }
        (MaintenanceRunner::Operator | MaintenanceRunner::NotOperator, false) => {
            MaintenanceCoverage::DisabledBySpec
        }
    }
}
