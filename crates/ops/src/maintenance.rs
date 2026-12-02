//! Maintenance reporting: the join behind `kubectl kopiur maintenance`.
//!
//! An out-of-band maintenance run is requested by stamping the
//! `run-requested`/`run-mode` annotations; the operator routes it through the
//! SAME mover/lease/single-flight path as the cron slots and answers in
//! `status.manualRun`. The pure decisions (does this Maintenance cover that
//! repository, what the patch looks like, has this request been answered) live
//! here next to the two thin kube calls that resolve the target and stamp it,
//! so every front end requests runs identically.

use chrono::{DateTime, SecondsFormat, Utc};
use kopiur_api::common::RepositoryKind;
use kopiur_api::consts::{RUN_MODE_ANNOTATION, RUN_REQUESTED_ANNOTATION};
use kopiur_api::{Maintenance, ManualRunMode, ManualRunPhase};
use kube::ResourceExt;
use kube::api::{Api, ListParams, Patch};

use crate::ctx::{OpsCtx, merge_patch_params};
use crate::error::{OpsError, classify_kube, scope_suffix};

/// Does this Maintenance cover the wanted repository `(kind, name, repo_ns)`?
/// `repo_ns` is the repository's own namespace (`None` for a
/// ClusterRepository). **Pure.**
///
/// Delegates to [`RepositoryRef::resolves_to`](kopiur_api::common::RepositoryRef::resolves_to)
/// with the Maintenance's namespace as the owner — exactly the rule the
/// controller uses to decide a repository is already maintained. So an absent
/// ref namespace means the Maintenance's own namespace, and an explicit
/// `spec.repository.namespace` covers that namespace's repository even when the
/// Maintenance lives elsewhere.
pub fn covers_repository(
    maint: &Maintenance,
    kind: RepositoryKind,
    name: &str,
    repo_ns: Option<&str>,
) -> bool {
    maint.spec.repository.resolves_to(
        maint.metadata.namespace.as_deref().unwrap_or_default(),
        kind,
        name,
        repo_ns,
    )
}

/// The annotation merge-patch for one run request. BOTH annotations are always
/// set — leaving a stale `run-mode: full` behind would silently upgrade the
/// next quick request. Pure.
pub fn run_patch(requested_at: &str, mode: ManualRunMode) -> serde_json::Value {
    serde_json::json!({
        "metadata": {
            "annotations": {
                RUN_REQUESTED_ANNOTATION: requested_at,
                RUN_MODE_ANNOTATION: mode.label(),
            }
        }
    })
}

/// Did `status.manualRun` answer THIS request (matching `requestedAt`)?
/// Exhaustive over [`ManualRunPhase`].
pub fn answered(
    maint: &Maintenance,
    requested_at: &str,
) -> Option<Result<Box<Maintenance>, Box<Maintenance>>> {
    let manual = maint.status.as_ref()?.manual_run.as_ref()?;
    if manual.requested_at.as_deref() != Some(requested_at) {
        return None;
    }
    match manual.phase.as_ref()? {
        ManualRunPhase::Running => None,
        ManualRunPhase::Succeeded => Some(Ok(Box::new(maint.clone()))),
        ManualRunPhase::Failed => Some(Err(Box::new(maint.clone()))),
        // Not an answer this build can read: keep waiting (the caller's own
        // timeout bounds it) rather than reporting a success or a failure we
        // cannot substantiate.
        ManualRunPhase::Unknown(_) => None,
    }
}

/// Failure detail from the conditions (the manual-run status itself has no
/// failure block; the reconciler writes the reason into conditions).
pub fn failure_detail(maint: &Maintenance, requested_at: &str) -> String {
    let name = maint.metadata.name.as_deref().unwrap_or("?");
    let condition_msg = maint
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .find(|c| c.status == "False" || c.reason == "ManualRunOutcomeLost")
        .map(|c| format!(" ({}): {}", c.reason, c.message))
        .unwrap_or_default();
    format!(
        "maintenance {name} manual run (requested {requested_at}) failed{condition_msg}\n\
         Find its Jobs with `kubectl get jobs -l kopiur.home-operations.com/maintenance={name}`\n"
    )
}

/// The lease-yield note for a "successful" run that did not actually run
/// (the mover yields when another owner holds the kopia maintenance lease and
/// takeoverPolicy forbids seizing it). Pure.
pub fn yield_note(maint: &Maintenance) -> Option<String> {
    let c = maint
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default()
        .iter()
        .find(|c| {
            c.reason == kopiur_api::maintenance::LEASE_HELD_BY_OTHER_REASON
                || c.reason == kopiur_api::maintenance::LEASE_TAKEOVER_PROMPT_REASON
        })?;
    Some(format!(
        "note: no maintenance ran because another owner holds the maintenance lease. {} \
         Fix: set spec.ownership.takeoverPolicy=Force to take it over.",
        c.message
    ))
}

/// Which Maintenance a run request targets. Closed enum: naming one directly
/// and finding the one covering a repository are the only two ways in, and
/// [`resolve`] `match`es them exhaustively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaintenanceTarget {
    /// The Maintenance with this name, in the context's namespace.
    Named(String),
    /// The single Maintenance covering this repository.
    ByRepository {
        /// Which repository CRD the name refers to.
        kind: RepositoryKind,
        /// The repository's name.
        name: String,
    },
}

/// Resolve the target Maintenance by name, or by the repository it covers.
/// Covering nothing is a not-found; covering more than once is ambiguous and
/// names the candidates rather than firing a run at a guess.
pub async fn resolve(ctx: &OpsCtx, target: &MaintenanceTarget) -> Result<Maintenance, OpsError> {
    let ns = ctx.namespace.as_str();
    let api: Api<Maintenance> = Api::namespaced(ctx.client.clone(), ns);
    let (kind, repo) = match target {
        MaintenanceTarget::Named(name) => {
            return api.get(name).await.map_err(|e| {
                classify_kube(
                    "get",
                    "Maintenance",
                    "maintenances",
                    Some(ns),
                    Some(name),
                    e,
                )
            });
        }
        MaintenanceTarget::ByRepository { kind, name } => (*kind, name.as_str()),
    };
    // A Maintenance may live in ANY namespace: a ClusterRepository's managed
    // one usually sits in the OPERATOR namespace, and a Repository can be
    // covered by a Maintenance elsewhere that names `spec.repository.namespace`
    // (the controller honours both). So list cluster-wide; for a Repository a
    // namespace-scoped user whose cluster-wide list is refused falls back to
    // `-n` (a cross-namespace Maintenance may then be missed, and NotFound says
    // so).
    let repo_ns = match kind {
        RepositoryKind::Repository => Some(ns),
        RepositoryKind::ClusterRepository => None,
    };
    let (listed, fell_back) = list_candidates(ctx, kind).await?;
    let mut covering: Vec<Maintenance> = listed
        .into_iter()
        .filter(|m| covers_repository(m, kind, repo, repo_ns))
        .collect();
    let kind_label = kind.kind_str();
    match covering.len() {
        1 => Ok(covering.remove(0)),
        0 => Err(OpsError::NotFound {
            kind: "Maintenance",
            plural: "maintenances",
            name: if fell_back {
                format!(
                    "(covering {kind_label}/{repo}; listing Maintenances in all namespaces \
                     was forbidden, so one in another namespace may cover it)"
                )
            } else {
                format!("(covering {kind_label}/{repo})")
            },
            scope: scope_suffix(Some(ns)),
            scope_flag: format!(" -n {ns}"),
        }),
        n => Err(OpsError::AmbiguousTarget {
            what: format!("{n} Maintenance objects cover {kind_label}/{repo}"),
            candidates: covering
                .iter()
                .map(|m| m.name_any())
                .collect::<Vec<_>>()
                .join(", "),
        }),
    }
}

/// List every Maintenance that could cover a `kind` repository: cluster-wide,
/// or — for a namespaced Repository when the cluster-wide list is Forbidden —
/// the context namespace only. The `bool` is `true` when that fallback was
/// taken.
async fn list_candidates(
    ctx: &OpsCtx,
    kind: RepositoryKind,
) -> Result<(Vec<Maintenance>, bool), OpsError> {
    let all: Api<Maintenance> = Api::all(ctx.client.clone());
    let err = match all.list(&ListParams::default()).await {
        Ok(list) => return Ok((list.items, false)),
        Err(e) => classify_kube("list", "Maintenance", "maintenances", None, None, e),
    };
    match (kind, err) {
        (RepositoryKind::Repository, OpsError::Forbidden { .. }) => {
            let ns = ctx.namespace.as_str();
            let api: Api<Maintenance> = Api::namespaced(ctx.client.clone(), ns);
            let list = api.list(&ListParams::default()).await.map_err(|e| {
                classify_kube("list", "Maintenance", "maintenances", Some(ns), None, e)
            })?;
            Ok((list.items, true))
        }
        (RepositoryKind::Repository | RepositoryKind::ClusterRepository, err) => Err(err),
    }
}

/// Stamp the run-request annotations on an already-resolved Maintenance and
/// return the `requestedAt` timestamp, which is the token `status.manualRun`
/// echoes back — [`answered`] matches on it so a PREVIOUS run's outcome can
/// never be mistaken for this one's.
///
/// The patch is issued where the Maintenance LIVES (a ClusterRepository's
/// managed Maintenance is typically in the operator namespace), not where the
/// caller happens to be scoped, and is attributed to `ctx.field_manager`
/// ([`merge_patch_params`]) so the write names the front end that made it.
pub async fn request_run(
    ctx: &OpsCtx,
    maint: &Maintenance,
    mode: ManualRunMode,
    now: DateTime<Utc>,
) -> Result<String, OpsError> {
    let name = maint.name_any();
    let ns = maint
        .metadata
        .namespace
        .clone()
        .unwrap_or_else(|| ctx.namespace.clone());
    let api: Api<Maintenance> = Api::namespaced(ctx.client.clone(), &ns);
    let requested_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let params = merge_patch_params(&ctx.field_manager);
    api.patch(
        &name,
        &params,
        &Patch::Merge(run_patch(&requested_at, mode)),
    )
    .await
    .map_err(|e| {
        classify_kube(
            "patch",
            "Maintenance",
            "maintenances",
            Some(&ns),
            Some(&name),
            e,
        )
    })?;
    Ok(requested_at)
}

#[cfg(test)]
mod tests;
