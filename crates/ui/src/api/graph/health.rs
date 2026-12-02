//! Health derivation for graph nodes and edges, from the objects' own status.

use std::collections::BTreeMap;
use std::sync::Arc;

use kopiur_api::common::RepositoryKind;
use kopiur_api::{Maintenance, RepositoryPhase};
use kopiur_ui_model::graph::{GateHit, GateSeverityView, GraphNode, Health};

use crate::api::covering_maintenances;

/// **Pure.** The colour of a repository node.
///
/// Precedence, most decisive first: a suspended repository is `Suspended`
/// whatever its phase says (the user asked for it, so it is not a fault); a
/// `Fail`-severity structural gate is `Failed` even at `phase: Ready`, because
/// the gate is exactly the case where the phase looks fine and the work is
/// wedged (#359); otherwise the phase decides. Exhaustive over
/// [`RepositoryPhase`], so a new phase cannot ship without a colour.
pub fn repository_health(
    phase: Option<&RepositoryPhase>,
    suspended: bool,
    gates: &[GateHit],
) -> Health {
    if suspended {
        return Health::Suspended;
    }
    if gates.iter().any(|g| g.severity == GateSeverityView::Error) {
        return Health::Failed;
    }
    match phase {
        Some(RepositoryPhase::Ready) => Health::Healthy,
        Some(RepositoryPhase::Degraded) => Health::Degraded,
        Some(RepositoryPhase::Failed) => Health::Failed,
        Some(RepositoryPhase::Pending) | Some(RepositoryPhase::Initializing) => Health::Pending,
        // A phase this build cannot interpret is never reported as ready.
        Some(RepositoryPhase::Unknown(_)) => Health::Unknown,
        None => Health::Unknown,
    }
}

/// **Pure.** The colour of a replication edge, given its projected phase and
/// whether the user suspended it.
///
/// `spec.suspend` is the ONLY source of "suspended" (#689): a `phase:
/// Suspended` while the spec is NOT suspended is a stale stamp from before
/// the resume (the controller rewrites it, but a row read in between, or an
/// older operator, still carries it), so it reads as pending, never as
/// suspended.
pub(super) fn replication_edge_health(
    phase: Option<&kopiur_ui_model::views::ReplicationPhaseView>,
    suspended: bool,
) -> Health {
    use kopiur_ui_model::views::ReplicationPhaseView as P;
    if suspended {
        return Health::Suspended;
    }
    match phase {
        Some(P::Succeeded) => Health::Healthy,
        Some(P::Replicating) | Some(P::Pending) => Health::Pending,
        Some(P::Failed) => Health::Failed,
        Some(P::Suspended) => Health::Pending,
        Some(P::Unknown { .. }) => Health::Unknown,
        None => Health::Unknown,
    }
}

/// Whether a `Maintenance` covering this repository is failing a run track.
///
/// A repository whose compaction has been failing is working but wrong, which is
/// what [`Health::Degraded`] means — and it is invisible in the repository's own
/// phase, because maintenance runs on its own object.
pub(super) fn maintenance_failing(
    maintenances: &[Arc<Maintenance>],
    kind: RepositoryKind,
    name: &str,
    namespace: Option<&str>,
) -> bool {
    // `namespace` is the repository's own: `covers_repository` resolves the
    // Maintenance's ref against it exactly as the controller does, so a failing
    // compaction in `backup` never colours `media`'s same-named repository.
    covering_maintenances(maintenances, kind, name, namespace).any(|m| {
        let status = m.status.as_ref();
        let failing = |track: Option<&kopiur_api::maintenance::RunStatus>| {
            track.and_then(|t| t.consecutive_failures).unwrap_or(0) > 0
        };
        failing(status.and_then(|s| s.quick.as_ref()))
            || failing(status.and_then(|s| s.full.as_ref()))
    })
}

/// Downgrade a healthy node when its maintenance is failing; leave every other
/// colour alone (a failed repository does not become "degraded").
pub(super) fn with_maintenance(health: Health, failing: bool) -> Health {
    match (health, failing) {
        (Health::Healthy, true) => Health::Degraded,
        (other, _) => other,
    }
}

/// An edge into a ghost node is failed, whatever it would otherwise have been:
/// the relationship cannot work if one end is not there.
pub(super) fn edge_health_for(
    nodes: &BTreeMap<String, GraphNode>,
    endpoint: &str,
    otherwise: Health,
) -> Health {
    match nodes.get(endpoint) {
        Some(node) if node.missing => Health::Failed,
        Some(_) | None => otherwise,
    }
}
