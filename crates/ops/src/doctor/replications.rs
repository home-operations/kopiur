//! `SnapshotReplication` health: each replication's source/destination
//! repositories resolved against the listed [`RepoSummary`] set.

use kopiur_api::common::RepositoryKind;
use kube::ResourceExt;
use kube::api::{Api, ListParams};

use super::{
    CheckResult, Denial, DoctorCheck, FindingKind, FindingSeverity, FindingTarget, ObjectFinding,
    Outcome, RepoSummary, degraded_for, failure_message, join_capped,
};
use crate::ctx::{OpsCtx, Scope};

/// Find the [`RepoSummary`] a replication ref resolves to. An absent ref
/// namespace means "same as the CR" for a namespaced Repository. Pure.
pub(super) fn find_replication_repo<'a>(
    repos: &'a [RepoSummary],
    rref: &kopiur_api::common::RepositoryRef,
    cr_namespace: &str,
) -> Option<&'a RepoSummary> {
    repos
        .iter()
        .find(|s| rref.resolves_to(cr_namespace, s.kind, &s.name, s.namespace.as_deref()))
}

/// Evaluate every listed `SnapshotReplication`. Pure, so the whole verdict
/// matrix is unit-testable from JSON fixtures.
///
/// - both refs must resolve to a listed repository AND that repository must be
///   `Ready` (a replication against a missing/unready repo cannot run) → Fail;
/// - `spec.suspend` → Warn (paused replication is a deliberate state, but a
///   forgotten one silently stops the off-site copy);
/// - phase `Failed` → Fail, surfacing the operator's own diagnosis (the
///   `Ready`/`Stalled` condition message the failed run's status body wrote);
/// - any `True` condition whose type names an identity Overlap (the runtime
///   backstop of the admission overlap check) → Warn with its message.
///
/// `repos` is `None` when the repository listing itself degraded — the ref
/// checks are skipped (warned about by the repositories check), the rest still
/// run. `all_namespaces` guards the resolve check: under a namespaced scope a
/// cross-namespace Repository ref is simply not listable, so "not found" there
/// proves nothing and is skipped rather than reported.
pub fn evaluate_snapshot_replications(
    items: &[kopiur_api::SnapshotReplication],
    repos: Option<&[RepoSummary]>,
    all_namespaces: bool,
) -> Outcome {
    snapshot_replications(items, repos, all_namespaces).0
}

/// [`evaluate_snapshot_replications`], with one [`ObjectFinding`] per problem
/// it names. Pure.
pub fn snapshot_replications(
    items: &[kopiur_api::SnapshotReplication],
    repos: Option<&[RepoSummary]>,
    all_namespaces: bool,
) -> (Outcome, Vec<ObjectFinding>) {
    use kopiur_api::SnapshotReplicationPhase;
    let mut fails: Vec<String> = Vec::new();
    let mut warns: Vec<String> = Vec::new();
    let mut objects: Vec<ObjectFinding> = Vec::new();
    for r in items {
        let ns = r.metadata.namespace.clone().unwrap_or_default();
        let label = format!("{ns}/{}", r.name_any());
        let target = FindingTarget::of(FindingKind::SnapshotReplication, &r.metadata);
        let mut fail = |line: String, message: String| {
            fails.push(line);
            objects.push(target.finding(FindingSeverity::Fail, message));
        };
        if let Some(repos) = repos {
            for (field, rref) in [
                ("sourceRef", &r.spec.source_ref),
                ("destinationRef", &r.spec.destination_ref),
            ] {
                let cross_ns_unlistable = !all_namespaces
                    && rref.kind == RepositoryKind::Repository
                    && rref.namespace.as_deref().is_some_and(|n| n != ns);
                if cross_ns_unlistable {
                    continue;
                }
                let ref_label = format!("{} {}", rref.kind.kind_str(), rref.name);
                let message = match find_replication_repo(repos, rref, &ns) {
                    None => Some(format!(
                        "{field} {ref_label} does not resolve to any listed repository"
                    )),
                    Some(repo) if repo.phase.as_deref() != Some("Ready") => Some(format!(
                        "{field} {ref_label} is not Ready ({}{})",
                        repo.phase.as_deref().unwrap_or("no status"),
                        repo.ready_message
                            .as_deref()
                            .map(|m| format!(": {m}"))
                            .unwrap_or_default()
                    )),
                    Some(_) => None,
                };
                if let Some(message) = message {
                    fail(format!("{label}: {message}"), message);
                }
            }
        }
        let conditions = r
            .status
            .as_ref()
            .map(|s| s.conditions.as_slice())
            .unwrap_or_default();
        // Exhaustive on purpose (phases ratchet): a future phase variant must
        // decide its doctor verdict here, not silently read as healthy.
        let failed = match r.status.as_ref().and_then(|s| s.phase.as_ref()) {
            Some(SnapshotReplicationPhase::Failed) => true,
            Some(
                SnapshotReplicationPhase::Pending
                | SnapshotReplicationPhase::Replicating
                | SnapshotReplicationPhase::Succeeded
                | SnapshotReplicationPhase::Suspended
                | SnapshotReplicationPhase::Unknown(_),
            )
            | None => false,
        };
        if failed {
            let message = format!(
                "last run Failed: {}",
                failure_message(conditions)
                    .unwrap_or_else(|| "(no condition message; kubectl describe it)".into())
            );
            fail(format!("{label} {message}"), message);
        }
        let mut warn = |line: String, message: String| {
            warns.push(line);
            objects.push(target.finding(FindingSeverity::Warn, message));
        };
        if r.spec.suspend {
            let message =
                "is suspended (spec.suspend: true); no replication runs until resumed".to_string();
            warn(format!("{label} {message}"), message);
        }
        // The runtime identity-overlap backstop: matched by type fragment so a
        // condition-name refinement operator-side surfaces here without a
        // plugin release (the same posture as the unregistered-gate report).
        for c in conditions {
            if c.status == "True" && c.type_.contains("Overlap") {
                let message = format!("{} — {}", c.type_, c.message);
                warn(format!("{label}: {message}"), message);
            }
        }
    }
    if !fails.is_empty() {
        fails.extend(warns);
        let outcome = Outcome::Fail {
            what: format!(
                "snapshot replications unhealthy: {}",
                join_capped(&fails, 5)
            ),
            why: "the replication cannot copy, so the off-site copy is going stale".into(),
            fix: "fix the named repository or ref; `kubectl describe snapshotreplication \
                  <name>` for events"
                .into(),
        };
        return (outcome, objects);
    }
    if warns.is_empty() {
        (Outcome::Pass, objects)
    } else {
        (Outcome::Warn(join_capped(&warns, 5)), objects)
    }
}

/// List `SnapshotReplication`s in scope and evaluate them. A 404 on the whole
/// resource (the CRD is newer than this cluster's operator) is a Pass — there
/// is nothing to check, and a brand-new check must not fail older installs.
///
/// `repo_denials` are the requests the repository listing was refused, when
/// that is why `repos` is `None`: the ref checks were skipped for them, so a
/// clean result is `NotPermitted` rather than a `Pass`.
pub(super) async fn check_snapshot_replications(
    ctx: &OpsCtx,
    repos: Option<&[RepoSummary]>,
    repo_denials: Vec<Denial>,
) -> CheckResult {
    let check = DoctorCheck::SnapshotReplications;
    let api: Api<kopiur_api::SnapshotReplication> = ctx.scoped_api();
    let items = match api.list(&ListParams::default()).await {
        Ok(l) => l.items,
        Err(kube::Error::Api(ae)) if ae.code == 404 => {
            return CheckResult::with_denials(check, Outcome::Pass, Vec::new(), repo_denials);
        }
        Err(e) => {
            let outcome = degraded_for("list", "snapshotreplications", ctx.scope.namespace(), &e);
            return CheckResult::with_denials(check, outcome, Vec::new(), repo_denials);
        }
    };
    let (outcome, objects) = snapshot_replications(&items, repos, matches!(ctx.scope, Scope::All));
    CheckResult::with_denials(check, outcome, objects, repo_denials)
}
