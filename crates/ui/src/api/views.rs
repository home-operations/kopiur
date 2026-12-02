//! Projecting CRD vocabulary into the wire's view types: phases, origins,
//! conditions, repository references and gate hits.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, Time};

use kopiur_api::common::{RepositoryKind, RepositoryRef, repo_key};
use kopiur_api::gates::{GateMatch, GateScope, GateSeverity, classify};
use kopiur_api::maintenance::ManualRunPhase;
use kopiur_api::repository_replication::RepositoryReplicationPhase;
use kopiur_api::restore::RestoreClaimPhase;
use kopiur_api::snapshot_replication::SnapshotReplicationPhase;
use kopiur_api::{Origin, RepositoryPhase, RestorePhase, SnapshotPhase};
use kopiur_ui_model::graph::{GateHit, GateSeverityView};
use kopiur_ui_model::views::{
    ConditionView, OriginView, ReplicationPhaseView, RepositoryPhaseView, RestorePhaseView,
    SnapshotPhaseView,
};

/// **Pure.** Project `Repository`/`ClusterRepository` `status.phase` onto the
/// wire enum. Exhaustive; `Unknown` carries the operator's string verbatim.
pub fn repo_phase_view(p: &RepositoryPhase) -> RepositoryPhaseView {
    match p {
        RepositoryPhase::Pending => RepositoryPhaseView::Pending,
        RepositoryPhase::Initializing => RepositoryPhaseView::Initializing,
        RepositoryPhase::Ready => RepositoryPhaseView::Ready,
        RepositoryPhase::Degraded => RepositoryPhaseView::Degraded,
        RepositoryPhase::Failed => RepositoryPhaseView::Failed,
        RepositoryPhase::Unknown(raw) => RepositoryPhaseView::Unknown { raw: raw.clone() },
    }
}

/// **Pure.** Project `Snapshot` `status.phase` onto the wire enum. Exhaustive.
pub fn snapshot_phase_view(p: &SnapshotPhase) -> SnapshotPhaseView {
    match p {
        SnapshotPhase::Pending => SnapshotPhaseView::Pending,
        SnapshotPhase::Running => SnapshotPhaseView::Running,
        SnapshotPhase::Succeeded => SnapshotPhaseView::Succeeded,
        SnapshotPhase::Failed => SnapshotPhaseView::Failed,
        SnapshotPhase::Deleting => SnapshotPhaseView::Deleting,
        SnapshotPhase::Discovered => SnapshotPhaseView::Discovered,
        SnapshotPhase::Unchanged => SnapshotPhaseView::Unchanged,
        SnapshotPhase::Unknown(raw) => SnapshotPhaseView::Unknown { raw: raw.clone() },
    }
}

/// **Pure.** Project `Restore` `status.phase` onto the wire enum. Exhaustive.
pub fn restore_phase_view(p: &RestorePhase) -> RestorePhaseView {
    match p {
        RestorePhase::Pending => RestorePhaseView::Pending,
        RestorePhase::Resolving => RestorePhaseView::Resolving,
        RestorePhase::Restoring => RestorePhaseView::Restoring,
        RestorePhase::Completed => RestorePhaseView::Completed,
        RestorePhase::Failed => RestorePhaseView::Failed,
        RestorePhase::Unknown(raw) => RestorePhaseView::Unknown { raw: raw.clone() },
    }
}

/// **Pure.** Project `RepositoryReplication` `status.phase` onto the wire enum.
/// Exhaustive.
///
/// The two replication kinds have *separate* phase enums in `kopiur_api` —
/// identical today, free to diverge — so this projection is written twice rather
/// than made generic. A shared function would need a trait whose only purpose is
/// to erase the distinction the API deliberately keeps.
pub fn repository_replication_phase_view(p: &RepositoryReplicationPhase) -> ReplicationPhaseView {
    match p {
        RepositoryReplicationPhase::Pending => ReplicationPhaseView::Pending,
        RepositoryReplicationPhase::Replicating => ReplicationPhaseView::Replicating,
        RepositoryReplicationPhase::Succeeded => ReplicationPhaseView::Succeeded,
        RepositoryReplicationPhase::Failed => ReplicationPhaseView::Failed,
        RepositoryReplicationPhase::Suspended => ReplicationPhaseView::Suspended,
        RepositoryReplicationPhase::Unknown(raw) => {
            ReplicationPhaseView::Unknown { raw: raw.clone() }
        }
    }
}

/// **Pure.** Project `SnapshotReplication` `status.phase` onto the wire enum.
/// Exhaustive. See [`repository_replication_phase_view`] for why there are two.
pub fn snapshot_replication_phase_view(p: &SnapshotReplicationPhase) -> ReplicationPhaseView {
    match p {
        SnapshotReplicationPhase::Pending => ReplicationPhaseView::Pending,
        SnapshotReplicationPhase::Replicating => ReplicationPhaseView::Replicating,
        SnapshotReplicationPhase::Succeeded => ReplicationPhaseView::Succeeded,
        SnapshotReplicationPhase::Failed => ReplicationPhaseView::Failed,
        SnapshotReplicationPhase::Suspended => ReplicationPhaseView::Suspended,
        SnapshotReplicationPhase::Unknown(raw) => {
            ReplicationPhaseView::Unknown { raw: raw.clone() }
        }
    }
}

/// **Pure.** The display string for a `Maintenance` manual-run phase.
///
/// `ManualRunView.phase` is a `String` on the wire rather than a view enum, so
/// the projection is [`kopiur_api::common::PhaseLabel::label`] — the same string
/// the operator wrote, `Unknown` included.
pub fn manual_run_phase_label(p: &ManualRunPhase) -> String {
    use kopiur_api::common::PhaseLabel as _;
    p.label().to_string()
}

/// **Pure.** The display string for one populator claim's phase. As with
/// [`manual_run_phase_label`], the wire field is a `String`.
pub fn restore_claim_phase_label(p: &RestoreClaimPhase) -> String {
    use kopiur_api::common::PhaseLabel as _;
    p.label().to_string()
}

/// **Pure.** Project `Snapshot` `status.origin` onto the wire enum. Exhaustive.
///
/// [`Origin`] has no `Unknown` variant — it is parsed strictly and an
/// unrecognized marker never decodes — so this mapping is total.
pub fn origin_view(o: Origin) -> OriginView {
    match o {
        Origin::Scheduled => OriginView::Scheduled,
        Origin::Manual => OriginView::Manual,
        Origin::Discovered => OriginView::Discovered,
        Origin::Adopted => OriginView::Adopted,
        Origin::Replicated => OriginView::Replicated,
    }
}

/// **Pure.** Flatten one `status.conditions[]` entry for display.
pub fn condition_view(c: &Condition) -> ConditionView {
    ConditionView {
        r#type: c.type_.clone(),
        status: c.status.clone(),
        reason: non_empty(&c.reason),
        message: non_empty(&c.message),
        last_transition_time: rfc3339(&c.last_transition_time),
    }
}

/// **Pure.** [`condition_view`] over a whole condition list.
pub fn conditions_view(conditions: &[Condition]) -> Vec<ConditionView> {
    conditions.iter().map(condition_view).collect()
}

/// `None` for an empty string, so an unset `reason`/`message` is omitted from
/// the JSON rather than rendered as an empty chip.
fn non_empty(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// **Pure.** A Kubernetes `Time` as RFC 3339, or `None` when it cannot be
/// represented.
pub fn rfc3339(t: &Time) -> Option<String> {
    kopiur_ops::snapshots::meta_time(t).map(|t| t.to_rfc3339())
}

/// **Pure.** When the object went wrong, as RFC 3339: the newest transition of
/// its `Stalled=True` / `Ready=False` conditions — the instant the doctor dates
/// its findings by. `None` while neither holds.
pub fn failing_since(conditions: &[Condition]) -> Option<String> {
    kopiur_ops::conditions::failing_since(conditions).map(|t| t.to_rfc3339())
}

/// **Pure.** The stable display key for a repository reference —
/// `Repository/<namespace>/<name>` or `ClusterRepository/<name>`.
///
/// This is [`repo_key`], not a second format: it is what the graph uses as a
/// node id and what every "same repository?" comparison in this crate compares,
/// so the string a user sees and the string the code joins on are one value.
/// `owner_ns` is the namespace an absent `ref.namespace` resolves against — the
/// referring object's own.
pub fn repo_ref_display(r: &RepositoryRef, owner_ns: Option<&str>) -> String {
    repo_key(r, owner_ns.unwrap_or_default())
}

/// **Pure.** The wire severity for one registry row.
///
/// THE projection from `kopiur_api`'s two-level severity onto the wire's, and
/// the only one: `gate_hits` and [`gates::descriptor`](crate::api::gates::descriptor)
/// both call it, so the severity a gate is *documented* with and the severity a
/// live hit *reports* cannot drift apart. They did — one shipped `Fail` and the
/// other `error` for the same registry row — which is what makes this a function
/// rather than two `match`es. Exhaustive.
pub fn gate_severity_view(severity: GateSeverity) -> GateSeverityView {
    match severity {
        GateSeverity::Fail => GateSeverityView::Error,
        GateSeverity::Warn => GateSeverityView::Warning,
    }
}

/// **Pure.** Every `Maintenance` that governs this repository.
///
/// `namespace` is the repository's own namespace (`None` for a
/// ClusterRepository) and is passed straight to
/// [`kopiur_ops::maintenance::covers_repository`], which resolves the
/// Maintenance's ref exactly as the controller does: an absent ref namespace
/// means the Maintenance's OWN namespace (so a `Maintenance` in `backup`
/// pointing at `Repository nas` never covers `Repository/media/nas` — the B-I1
/// regression), and an explicit `spec.repository.namespace` covers that
/// namespace's repository wherever the Maintenance lives.
///
/// One helper rather than a rule written twice: the repository detail screen and
/// the fleet graph both read it, so they cannot disagree.
pub fn covering_maintenances<'a>(
    maintenances: &'a [std::sync::Arc<kopiur_api::Maintenance>],
    kind: RepositoryKind,
    name: &'a str,
    namespace: Option<&'a str>,
) -> impl Iterator<Item = &'a std::sync::Arc<kopiur_api::Maintenance>> {
    maintenances
        .iter()
        .filter(move |m| kopiur_ops::maintenance::covers_repository(m, kind, name, namespace))
}

/// **Pure.** Which structural gates a resource's live conditions have tripped.
///
/// `covers` is the scope predicate for the kind being inspected — one of
/// [`GateScope`]'s `covers_*` methods — so a `Snapshot`'s conditions are never
/// matched against a `Repository`-only gate.
///
/// # One hit per condition
///
/// A live condition is identified by [`StructuralGate::matches`]
/// (type + status + reason), which selects exactly one registry row. Filtering
/// on [`StructuralGate::trips`] alone would double-report every condition whose
/// `type` has several registered reasons. But `matches` alone would go *silent*
/// on a reason a newer operator invented, which is the failure #359 was, so a
/// condition that trips a gate's polarity with an unregistered reason still
/// yields a hit — carrying the operator's own reason string and the tripping
/// row's severity.
///
/// [`StructuralGate::matches`]: kopiur_api::gates::StructuralGate::matches
/// [`StructuralGate::trips`]: kopiur_api::gates::StructuralGate::trips
pub fn gate_hits(conditions: &[Condition], covers: fn(GateScope) -> bool) -> Vec<GateHit> {
    conditions
        .iter()
        .filter_map(|c| {
            // Severity policy, chosen explicitly: a known row and an
            // unregistered trip both report the row's severity (#359).
            let severity = match classify(&c.type_, &c.status, &c.reason, covers)? {
                GateMatch::Known(row) | GateMatch::Unregistered(row) => row.severity,
            };
            Some(GateHit {
                condition: c.type_.clone(),
                reason: c.reason.clone(),
                severity: gate_severity_view(severity),
                message: c.message.clone(),
            })
        })
        .collect()
}
