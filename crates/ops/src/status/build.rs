//! [`build_report`]: the pure join from gathered objects to a [`StatusReport`],
//! with every filter and roll-up rule.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::{PhaseLabel, RepositoryKind, repo_key};
use kopiur_api::consts::{
    MAINTENANCE_CONFIGURED_CONDITION, MAINTENANCE_MANAGED_BY_SERVER_REASON, READY_CONDITION,
    STALLED_CONDITION,
};
use kopiur_api::repository::AnyRepository;
use kopiur_api::{Restore, RestorePhase, SnapshotPhase, SnapshotPolicy, SnapshotReplication};
use kube::ResourceExt;

use super::rows::{maintenance_row, policy_row, schedule_row};
use super::{RepoRow, SnapshotReplicationRow, StalledRow, StatusInputs, StatusReport};
use crate::format::EMPTY_CELL;
use crate::snapshots::{RepoFilter, matches_repository};

pub(super) fn condition<'a>(conditions: &'a [Condition], type_: &str) -> Option<&'a Condition> {
    conditions.iter().find(|c| c.type_ == type_)
}

/// The `stalled` row for an object whose conditions carry `Stalled=True`, or
/// `None`. **Pure.** Dated by the condition's own transition: when it went
/// wrong, not when the object was made.
pub(super) fn stalled_row<K: ResourceExt>(
    kind: &str,
    obj: &K,
    conditions: &[Condition],
) -> Option<StalledRow> {
    let c = conditions
        .iter()
        .find(|c| c.type_ == STALLED_CONDITION && c.status == "True")?;
    Some(StalledRow {
        kind: kind.to_string(),
        object: format!("{}/{}", obj.namespace().unwrap_or_default(), obj.name_any()),
        message: c.message.clone(),
        since: crate::snapshots::meta_time(&c.last_transition_time).map(|t| t.to_rfc3339()),
    })
}

/// Is a Snapshot non-terminal? The api's [`SnapshotPhase::is_terminal`] is
/// the one definition: `Deleting` is in-flight (a wedged finalizer is work, not
/// a finished object) and so is an unrecognized phase; no status yet (`None`)
/// is in-flight too.
pub(super) fn snapshot_in_flight(phase: Option<&SnapshotPhase>) -> bool {
    phase.is_none_or(|p| !p.is_terminal())
}

/// Is a Restore non-terminal? Delegates to [`RestorePhase::is_terminal`];
/// `None` is in-flight.
pub(super) fn restore_in_flight(phase: Option<&RestorePhase>) -> bool {
    phase.is_none_or(|p| !p.is_terminal())
}

/// Does this repository row match the resolved `--repository` filter?
/// Namespace-aware: two Repositories named `nas` in different namespaces are
/// different repositories.
pub(super) fn repo_matches(
    filter: Option<&RepoFilter>,
    kind: RepositoryKind,
    name: &str,
    namespace: Option<&str>,
) -> bool {
    match filter {
        None => true,
        Some(f) => {
            f.kind == kind
                && f.name == name
                && match kind {
                    RepositoryKind::ClusterRepository => true,
                    RepositoryKind::Repository => f.namespace.as_deref() == namespace,
                }
        }
    }
}

/// Render a policy's repository target for the status table. A display path
/// has no error surface, so the invalid/multi shapes get honest placeholders
/// instead of a silent repository #1 — the per-repository detail for a
/// multi-repo policy lives in `kubectl get snapshotpolicy` (the
/// `Repositories` print column renders `status.repositorySummary`).
///
/// The single repository is named by [`repo_key`] — `Repository/<ns>/<name>`,
/// an absent ref namespace being the policy's — so same-named repositories in
/// different namespaces stay distinguishable under `-A`, as in the console.
pub(super) fn policy_repository_display(
    spec: &kopiur_api::SnapshotPolicySpec,
    policy_ns: &str,
) -> String {
    use kopiur_api::PolicyRepositories;
    match kopiur_api::policy_repositories(spec) {
        Ok(PolicyRepositories::Single(r)) => repo_key(r, policy_ns),
        Ok(PolicyRepositories::Multi(refs)) => format!("(multiple: {})", refs.len()),
        Err(_) => "(invalid)".to_string(),
    }
}

/// Does ANY of a policy's repository refs (`spec.repository` /
/// `spec.repositories`) match the filter? An absent ref namespace means "same
/// as the policy" for a namespaced Repository. Any-of, so a multi-repo policy
/// shows up under every repository it targets.
pub(super) fn policy_matches(filter: Option<&RepoFilter>, policy: &SnapshotPolicy) -> bool {
    let Some(f) = filter else { return true };
    let ns = policy.metadata.namespace.as_deref();
    kopiur_api::repository_refs(&policy.spec).any(|rref| f.matches_ref(rref, ns))
}

/// Does a `SnapshotReplication` touch the filtered repository — as its source
/// OR its destination? An absent ref namespace means "same as the CR" for a
/// namespaced Repository.
pub(super) fn replication_matches(filter: Option<&RepoFilter>, r: &SnapshotReplication) -> bool {
    let Some(f) = filter else { return true };
    let cr_ns = r.metadata.namespace.as_deref();
    f.matches_ref(&r.spec.source_ref, cr_ns) || f.matches_ref(&r.spec.destination_ref, cr_ns)
}

/// Build the snapshot-replication row from a typed object. Pure.
pub(super) fn snapshot_replication_row(r: &SnapshotReplication) -> SnapshotReplicationRow {
    let status = r.status.as_ref();
    let conditions = status.map(|s| s.conditions.as_slice()).unwrap_or_default();
    let ns = r.metadata.namespace.as_deref().unwrap_or_default();
    SnapshotReplicationRow {
        name: r.name_any(),
        namespace: r.metadata.namespace.clone().unwrap_or_default(),
        // Namespace-qualified via `repo_key`, the console's rendering.
        source: repo_key(&r.spec.source_ref, ns),
        destination: repo_key(&r.spec.destination_ref, ns),
        phase: status
            .and_then(|s| s.phase.as_ref())
            .map(|p| p.label().to_string())
            .unwrap_or_else(|| EMPTY_CELL.into()),
        suspended: r.spec.suspend,
        last_replicated: status.and_then(|s| s.last_replicated.clone()),
        last_run: status.and_then(|s| s.last_run),
        problem: condition(conditions, READY_CONDITION)
            .filter(|c| c.status != "True")
            .map(|c| c.message.clone()),
    }
}

/// Does a Restore belong to the filtered repository? Matches the pinned
/// `status.resolved.repository`, the explicit `spec.repository`, or — for a
/// fromPolicy source — a kept policy `(namespace, name)`.
pub(super) fn restore_matches(
    filter: Option<&RepoFilter>,
    kept_policies: &std::collections::BTreeSet<(String, String)>,
    restore: &Restore,
) -> bool {
    let Some(f) = filter else { return true };
    let restore_ns = restore.metadata.namespace.as_deref();
    let ref_matches = |rref: &kopiur_api::common::RepositoryRef| f.matches_ref(rref, restore_ns);
    if let Some(rref) = restore
        .status
        .as_ref()
        .and_then(|s| s.resolved.as_ref())
        .and_then(|r| r.repository.as_ref())
        && ref_matches(rref)
    {
        return true;
    }
    if let Some(rref) = restore.spec.repository.as_ref()
        && ref_matches(rref)
    {
        return true;
    }
    if let kopiur_api::RestoreSource::FromPolicy(c) = &restore.spec.source {
        let policy_ns = c
            .namespace
            .clone()
            .or_else(|| restore.metadata.namespace.clone())
            .unwrap_or_default();
        return kept_policies.contains(&(policy_ns, c.name.clone()));
    }
    false
}

/// Build the repository row for either kind. Pure.
pub(super) fn repo_row(repo: AnyRepository<'_>) -> RepoRow {
    let conditions = repo.conditions();
    let phase = repo
        .phase()
        .map(|p| p.label().to_string())
        .unwrap_or_else(|| EMPTY_CELL.into());
    let maintenance = match repo.spec_backend().kopia_server() {
        // Whoever runs the server runs it, so its absence here is nothing to look into.
        Some(_) => MAINTENANCE_MANAGED_BY_SERVER_REASON.to_string(),
        None => condition(conditions, MAINTENANCE_CONFIGURED_CONDITION)
            .map(|c| {
                if c.status == "True" {
                    "configured".to_string()
                } else {
                    c.reason.clone()
                }
            })
            .unwrap_or_else(|| EMPTY_CELL.into()),
    };
    let problem = match phase.as_str() {
        "Ready" => None,
        _ => condition(conditions, READY_CONDITION)
            .filter(|c| c.status != "True")
            .map(|c| c.message.clone()),
    };
    let catalog = repo.catalog();
    RepoRow {
        kind: repo.kind().kind_str().to_string(),
        name: repo.name_any(),
        namespace: repo.namespace().map(str::to_string),
        phase,
        backend: repo
            .backend_status()
            .map_or_else(|| EMPTY_CELL.into(), str::to_string),
        mode: format!("{:?}", repo.mode()),
        suspended: repo.suspend(),
        maintenance,
        cluster: repo.identity_cluster().map(str::to_string),
        foreign_snapshots: catalog.and_then(|c| c.foreign_snapshot_count),
        discovered: catalog.and_then(|c| c.discovered_backup_count),
        coverage: catalog.and_then(|c| c.coverage.clone()),
        problem,
    }
}

/// Join the gathered objects into the report, applying `repo_filter` to every
/// section. Pure — no cluster, no clock.
pub fn build_report(inputs: &StatusInputs, repo_filter: Option<&RepoFilter>) -> StatusReport {
    let mut report = StatusReport {
        notes: inputs.notes.clone(),
        ..StatusReport::default()
    };

    // Repositories (namespaced) + ClusterRepositories (always cluster-scoped).
    let repos = inputs.repositories.iter().map(AnyRepository::from);
    let cluster = inputs.cluster_repositories.iter().map(AnyRepository::from);
    for repo in repos.chain(cluster) {
        if repo_matches(repo_filter, repo.kind(), &repo.name_any(), repo.namespace()) {
            report.repositories.push(repo_row(repo));
        }
    }

    // Policies + their schedules.
    let kept_policies: Vec<&SnapshotPolicy> = inputs
        .policies
        .iter()
        .filter(|p| policy_matches(repo_filter, p))
        .collect();
    // Keyed by (namespace, name): policyRefs are namespace-local, and two
    // namespaces may both have a policy named `nightly`.
    let kept_keys: std::collections::BTreeSet<(String, String)> = kept_policies
        .iter()
        .map(|p| {
            (
                p.metadata.namespace.clone().unwrap_or_default(),
                p.name_any(),
            )
        })
        .collect();
    for policy in &kept_policies {
        let status = policy.status.as_ref();
        report.policies.push(policy_row(policy));
        let conditions = status.map(|s| s.conditions.as_slice());
        report.stalled.extend(stalled_row(
            "SnapshotPolicy",
            *policy,
            conditions.unwrap_or_default(),
        ));
    }
    for schedule in &inputs.schedules {
        let policy = schedule
            .spec
            .policy_ref
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "(selector)".to_string());
        // Under --repository, keep a schedule only when its policy was kept
        // (selector-based schedules are kept — their fan-out is dynamic).
        if repo_filter.is_some()
            && schedule.spec.policy_ref.is_some()
            && !kept_keys.contains(&(
                schedule.metadata.namespace.clone().unwrap_or_default(),
                policy.clone(),
            ))
        {
            continue;
        }
        let conditions = schedule.status.as_ref().map(|s| s.conditions.as_slice());
        report.stalled.extend(stalled_row(
            "SnapshotSchedule",
            schedule,
            conditions.unwrap_or_default(),
        ));
        report.schedules.push(schedule_row(schedule, policy));
    }

    // Maintenances — absent when the CRD is not installed, like
    // SnapshotReplications below. Kept under --repository when they govern
    // the filtered repository.
    for m in inputs.maintenances.iter().flatten() {
        let ns = m.metadata.namespace.as_deref();
        if repo_filter.is_some_and(|f| !f.matches_ref(&m.spec.repository, ns)) {
            continue;
        }
        let conditions = m.status.as_ref().map(|s| s.conditions.as_slice());
        report.stalled.extend(stalled_row(
            "Maintenance",
            m,
            conditions.unwrap_or_default(),
        ));
        report.maintenances.push(maintenance_row(m));
    }

    // SnapshotReplications — absent when the CRD is not installed, which
    // renders as an empty section rather than breaking the overview.
    for r in inputs.snapshot_replications.iter().flatten() {
        if !replication_matches(repo_filter, r) {
            continue;
        }
        let conditions = r.status.as_ref().map(|s| s.conditions.as_slice());
        report.stalled.extend(stalled_row(
            "SnapshotReplication",
            r,
            conditions.unwrap_or_default(),
        ));
        report
            .snapshot_replications
            .push(snapshot_replication_row(r));
    }

    // In-flight + stalled work.
    for snap in &inputs.snapshots {
        let status = snap.status.as_ref();
        // UID-label (discovered) / pinned-resolved-ref (produced) matching —
        // the same logic `snapshots list --repository` uses.
        if let Some(f) = repo_filter
            && !matches_repository(snap, f)
        {
            continue;
        }
        if snapshot_in_flight(status.and_then(|s| s.phase.as_ref())) {
            report.in_flight.snapshots += 1;
        }
        let conditions = status.map(|s| s.conditions.as_slice());
        report.stalled.extend(stalled_row(
            "Snapshot",
            snap,
            conditions.unwrap_or_default(),
        ));
    }
    for restore in &inputs.restores {
        if !restore_matches(repo_filter, &kept_keys, restore) {
            continue;
        }
        let status = restore.status.as_ref();
        if restore_in_flight(status.and_then(|s| s.phase.as_ref())) {
            report.in_flight.restores += 1;
        }
        let conditions = status.map(|s| s.conditions.as_slice());
        report.stalled.extend(stalled_row(
            "Restore",
            restore,
            conditions.unwrap_or_default(),
        ));
    }

    report
}
