//! The policy's repository targets and the READY subset (#368 M10, #689):
//! resolving each target (with its identity), partitioning by availability, the
//! `RepositoriesReady` gate message, and the two park paths (suspended policy,
//! no ready repository).

use kube::runtime::controller::Action;

use kopiur_api::common::RepositoryRef;

use super::identity::resolve_config_identity;
use super::reconcile::PolicyPass;
use crate::error::Result;
use crate::io;

/// The policy's targets that are held out of the ready subset, split by WHY
/// (#689): not Ready (a fault to repair) vs suspended (a deliberate pause to
/// lift). Keys are normalized [`kopiur_api::common::repo_key`]s, in spec order.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct HeldRepositories {
    pub(super) not_ready: Vec<String>,
    pub(super) suspended: Vec<String>,
}

impl HeldRepositories {
    /// Record one target's availability; `true` = it joins the ready subset.
    /// Exhaustive over [`io::RepositoryAvailability`].
    pub(super) fn record(&mut self, availability: io::RepositoryAvailability, key: String) -> bool {
        match availability {
            io::RepositoryAvailability::Available => true,
            io::RepositoryAvailability::NotReady => {
                self.not_ready.push(key);
                false
            }
            io::RepositoryAvailability::Suspended => {
                self.suspended.push(key);
                false
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.not_ready.is_empty() && self.suspended.is_empty()
    }

    /// The `Ready=False` reason while something is held: `RepositorySuspended`
    /// only when every held repository is suspended (nothing is broken, it is
    /// all a pause); any not-Ready repository keeps `RepositoryNotReady`.
    pub(super) fn ready_reason(&self) -> &'static str {
        if self.not_ready.is_empty() && !self.suspended.is_empty() {
            crate::consts::REPOSITORY_SUSPENDED_REASON
        } else {
            crate::consts::REPOSITORY_NOT_READY_REASON
        }
    }
}

/// **Pure.** The actionable message for the `RepositoriesReady=False` gate,
/// naming every held repository and why. Deterministic (spec order) so the
/// guarded status write stays a no-op while the hold persists.
pub(super) fn policy_repo_gate_message(held: &HeldRepositories) -> String {
    let mut parts = Vec::new();
    if !held.not_ready.is_empty() {
        parts.push(format!(
            "repository(ies) not Ready: {}. Work against them waits until they recover",
            held.not_ready.join(", ")
        ));
    }
    if !held.suspended.is_empty() {
        parts.push(format!(
            "repository(ies) suspended (spec.suspend: true): {}. Work against them waits \
             until they are unsuspended (Fix: set spec.suspend: false)",
            held.suspended.join(", ")
        ));
    }
    format!("{}; available repositories keep going.", parts.join("; "))
}

/// **Pure.** The `status.repositorySummary` print-column value (#368 B1): the
/// comma-joined repository names — the one name for the single-repo shape —
/// capped near a kubectl column width with a ` +N` overflow marker.
pub fn repository_summary_string(names: &[&str]) -> String {
    const CAP: usize = 63;
    let mut out = String::new();
    let mut included = 0usize;
    for (i, n) in names.iter().enumerate() {
        let candidate = if out.is_empty() {
            (*n).to_string()
        } else {
            format!("{out}, {n}")
        };
        let remaining_after = names.len() - i - 1;
        let suffix = if remaining_after > 0 {
            format!(" +{remaining_after}").len()
        } else {
            0
        };
        // The first name always renders (a DNS-1123 name fits the cap alone).
        if i > 0 && candidate.len() + suffix > CAP {
            break;
        }
        out = candidate;
        included = i + 1;
    }
    let more = names.len() - included;
    if more > 0 {
        format!("{out} +{more}")
    } else {
        out
    }
}

/// One (repository, identity-under-that-repository) target of a live
/// `SnapshotPolicy`, resolved by `reconcile_inner` once per reconcile. The
/// unit of identity is the PAIR — a multi-repo policy legitimately resolves N
/// identities, one under each repository's `identityDefaults`.
pub(super) struct PolicyRepoTarget {
    /// The spec's ref for this repository, as written.
    pub(super) rref: RepositoryRef,
    /// The resolved repository surface.
    pub(super) repo: io::ResolvedRepository,
    /// The policy's identity + sources resolved under THIS repository's
    /// `identityDefaults`.
    pub(super) resolved: kopiur_api::snapshot_policy::ResolvedPolicy,
}

/// Park a suspended policy: `Ready=False` (`Suspended`) under a guarded write,
/// then back off long.
pub(super) async fn park_suspended(pass: &PolicyPass<'_>) -> Result<Action> {
    let conditions = io::set_ready(
        &pass.existing,
        pass.generation,
        io::ReadyOutcome::Reconciling,
        "Suspended",
        "SnapshotPolicy is suspended (spec.suspend); skipping retention and backups",
    );
    // #892: a suspended policy runs no verify grid, so nothing it was waiting
    // for will start; heal a standing `VerificationQueued=True` here.
    let conditions =
        super::verify_queue::heal_parked_verification_queue(conditions, pass.generation);
    pass.patch_guarded(parked_body(pass, conditions)?).await?;
    Ok(Action::requeue(std::time::Duration::from_secs(300)))
}

/// Resolve every target repository and the policy's identity under each one's
/// `identityDefaults`, in spec order.
pub(super) async fn resolve_policy_targets(
    pass: &PolicyPass<'_>,
    repo_targets: &[&RepositoryRef],
) -> Result<Vec<PolicyRepoTarget>> {
    let mut targets: Vec<PolicyRepoTarget> = Vec::with_capacity(repo_targets.len());
    for rref in repo_targets {
        // Launch-side resolution (identity/retention/verification inputs) —
        // store-backed point read (#382 M2); the deletion cascade keeps the
        // live resolver.
        // Tenancy (#677): admission defers the allowedNamespaces gate when the
        // ClusterRepository did not exist yet, so it is enforced here, before
        // any work against the repository.
        io::ensure_consumer_tenancy(pass.ctx, rref, &pass.namespace).await?;
        io::ensure_policy_fits_repository(pass.ctx, &pass.config.spec, rref, &pass.namespace)
            .await?;
        let repo = io::resolve_repository_ref_cached(pass.ctx, rref, &pass.namespace).await?;
        let resolved = resolve_config_identity(
            pass.config,
            &pass.namespace,
            repo.identity_defaults.as_ref(),
        )?;
        targets.push(PolicyRepoTarget {
            rref: (*rref).clone(),
            repo,
            resolved,
        });
    }
    Ok(targets)
}

/// Partition `targets` by repository availability into the READY subset (spec
/// order) and the held ones, split by why.
pub(super) async fn partition_ready<'t>(
    pass: &PolicyPass<'_>,
    targets: &'t [PolicyRepoTarget],
) -> Result<(Vec<&'t PolicyRepoTarget>, HeldRepositories)> {
    let mut ready: Vec<&PolicyRepoTarget> = Vec::new();
    let mut held = HeldRepositories::default();
    for t in targets {
        let availability =
            io::repository_availability_cached(pass.ctx, &t.rref, &pass.namespace).await?;
        if held.record(
            availability,
            kopiur_api::common::repo_key(&t.rref, &pass.namespace),
        ) {
            ready.push(t);
        }
    }
    Ok((ready, held))
}

/// Park a policy with NO ready repository: Reconciling + the registered
/// `RepositoriesReady` gate, then poll readiness on the 15s cadence.
pub(super) async fn park_all_held(
    pass: &PolicyPass<'_>,
    held: &HeldRepositories,
    gate_message: &str,
) -> Result<Action> {
    let conditions = io::set_ready(
        &pass.existing,
        pass.generation,
        io::ReadyOutcome::Reconciling,
        held.ready_reason(),
        gate_message,
    );
    let conditions = io::upsert_gate(
        &conditions,
        &kopiur_api::gates::POLICY_REPOSITORY_NOT_READY_GATE,
        gate_message,
        pass.generation,
    );
    // #892: with no ready repository the verify grid does not run either.
    let conditions =
        super::verify_queue::heal_parked_verification_queue(conditions, pass.generation);
    pass.patch_guarded(parked_body(pass, conditions)?).await?;
    Ok(Action::requeue(std::time::Duration::from_secs(15)))
}

/// The parked status body: the conditions, plus — #871 — a fresh
/// `spec.trigger.manual` token recorded `Pending` / `WaitingForPolicy`
/// ([`super::trigger::parked_trigger_status`]), so GitOps sees the request was
/// observed while the policy's own hold explains why it waits.
fn parked_body(
    pass: &PolicyPass<'_>,
    conditions: Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition>,
) -> Result<serde_json::Value> {
    let mut body =
        serde_json::json!({ "observedGeneration": pass.generation, "conditions": conditions });
    if let Some(t) = super::trigger::parked_trigger_status(pass.config, chrono::Utc::now()) {
        let stored = pass.config.status.as_ref().and_then(|s| s.trigger.as_ref());
        body["trigger"] = super::trigger::trigger_status_patch(stored, &t)?;
    }
    Ok(body)
}
