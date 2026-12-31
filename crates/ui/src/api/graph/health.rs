//! Health derivation for graph nodes and edges, from the objects' own status.

use std::collections::BTreeMap;
use std::sync::Arc;

use kopiur_api::common::RepositoryKind;
use kopiur_api::gates::GateScope;
use kopiur_api::snapshot_policy::repository_refs;
use kopiur_api::{
    Maintenance, RepositoryPhase, RepositoryReplication, SnapshotPolicy, SnapshotReplication,
};
use kopiur_ops::run_outcome::last_run_failure;
use kopiur_ui_model::graph::{GateHit, GateSeverityView, GraphNode, Health, NodePresence};

use crate::api::repository_refs::ListedRepositories;
use crate::api::{
    covering_maintenances, gate_hits, repository_replication_phase_view,
    snapshot_replication_phase_view,
};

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
    if has_error_gate(gates) {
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

/// **Pure.** A `RepositoryReplication`'s state. The graph's edge, the overview's
/// tally and nothing else: `spec.suspend` decides "suspended", as the lists show.
pub fn repository_replication_health(r: &RepositoryReplication) -> Health {
    let phase = r.status.as_ref().and_then(|s| s.phase.as_ref());
    let phase = phase.map(repository_replication_phase_view);
    replication_edge_health(phase.as_ref(), r.spec.suspend)
}

/// **Pure.** A `SnapshotReplication`'s state, by the same rule.
pub fn snapshot_replication_health(r: &SnapshotReplication) -> Health {
    let phase = r.status.as_ref().and_then(|s| s.phase.as_ref());
    let phase = phase.map(snapshot_replication_phase_view);
    replication_edge_health(phase.as_ref(), r.spec.suspend)
}

/// **Pure.** A policy's state, for its graph node, its row and the overview.
///
/// A policy publishes no health. It is suspended, or failed while an
/// error-severity gate holds it, its latest completed run failed (whatever its
/// readiness mode: that decides `Ready`, and doctor fails on it either way) or
/// none of its repositories exist (it cannot back up anywhere), or degraded while only some of them exist. It is unknown
/// while it names a repository the caller may not see: that one may not exist,
/// and calling the policy healthy would hide it. Else healthy.
pub fn policy_health(p: &SnapshotPolicy, listed: &ListedRepositories) -> Health {
    if p.spec.suspend {
        return Health::Suspended;
    }
    let conditions = p
        .status
        .as_ref()
        .map_or(&[][..], |s| s.conditions.as_slice());
    if has_error_gate(&gate_hits(conditions, GateScope::covers_snapshot_policy))
        || last_run_failure(conditions).is_some()
    {
        return Health::Failed;
    }
    let missing = listed.missing_for(p).len();
    if missing > 0 {
        return if missing == repository_refs(&p.spec).count() {
            Health::Failed
        } else {
            Health::Degraded
        };
    }
    if listed.not_visible_for(p).is_empty() {
        Health::Healthy
    } else {
        Health::Unknown
    }
}

/// **Pure.** Whether any of these gates means wedged work, not a choice.
pub fn has_error_gate(gates: &[GateHit]) -> bool {
    gates.iter().any(|g| match g.severity {
        GateSeverityView::Error => true,
        GateSeverityView::Warning => false,
    })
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

/// An edge into a missing node is failed, whatever it would otherwise have
/// been: the relationship cannot work if one end is not there. Into a node this
/// view cannot see it is unknown.
pub(super) fn edge_health_for(
    nodes: &BTreeMap<String, GraphNode>,
    endpoint: &str,
    otherwise: Health,
) -> Health {
    match nodes.get(endpoint) {
        Some(node) => match node.presence {
            NodePresence::Present => otherwise,
            NodePresence::Missing => Health::Failed,
            NodePresence::NotVisible => Health::Unknown,
        },
        None => otherwise,
    }
}
