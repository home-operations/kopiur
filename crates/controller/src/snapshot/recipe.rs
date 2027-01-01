//! Resolving a `Snapshot`'s recipe: its `SnapshotPolicy`, the EFFECTIVE
//! repository the run targets, and that repository's resolved surface — live
//! for the deletion paths, store-backed for launch and pin.

use kube::{Api, Resource};

use kopiur_api::common::RepositoryRef;
use kopiur_api::{Snapshot, SnapshotPolicy};

use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};

use super::{Pass, Recipe, existing_conditions};

/// Resolve the recipe for a launch. A missing `tls.caBundleRef` ConfigMap
/// surfaces as the structural CredentialsAvailable gate
/// (MISSING_CA_BUNDLE_GATE): the retry is transient, but a ConfigMap nobody
/// creates never self-heals, and the park at `Pending` must be visible to
/// doctor (#359).
pub(super) async fn resolve_launch_recipe(pass: &Pass<'_>) -> Result<Recipe> {
    let (ctx, backup, api, namespace, name) = pass.parts();
    match resolve_recipe_cached(ctx, backup, namespace).await {
        Ok((config, repo_ref, repo)) => {
            // Before anything is staged for a run that could get no credentials.
            io::ensure_credentials_namespace(&repo, namespace)?;
            Ok(Recipe {
                config,
                repo_ref,
                repo,
            })
        }
        Err(Error::MissingCaBundle(msg)) => {
            let existing = existing_conditions(backup);
            let conditions = io::upsert_gate(
                &existing,
                &kopiur_api::gates::MISSING_CA_BUNDLE_GATE,
                &msg,
                backup.meta().generation,
            );
            io::patch_status(
                api,
                name,
                serde_json::json!({ "phase": "Pending", "conditions": conditions }),
            )
            .await?;
            io::publish_missing_ca_bundle_event(ctx, backup, &msg).await;
            Err(Error::MissingCaBundle(msg))
        }
        Err(e) => Err(e),
    }
}

/// Resolve a `Snapshot`'s referenced `SnapshotPolicy`, the EFFECTIVE repository
/// this child runs against, and that repository's resolved surface. Cluster
/// references and non-filesystem backends still resolve here; backend-specific
/// behavior is decided downstream.
///
/// The repository is the shared pin-aware decision
/// ([`kopiur_api::snapshot::effective_repository_ref`]): a pinned child of a
/// multi-repo policy proceeds against ITS pinned member; an unpinned child of a
/// multi-repo policy — or a pin the recipe no longer lists — is a terminal
/// validation error, never a silent repository #1 pick. Single-repo children
/// resolve exactly as before.
pub(super) async fn resolve_recipe(
    ctx: &Context,
    backup: &Snapshot,
    namespace: &str,
) -> Result<(SnapshotPolicy, RepositoryRef, ResolvedRepository)> {
    let policy_ref = backup
        .spec
        .policy_ref
        .as_ref()
        .ok_or_else(|| Error::Invariant("produced Snapshot has no policyRef".into()))?;
    let cfg_ns = policy_ref.namespace.as_deref().unwrap_or(namespace);
    let cfg_api: Api<SnapshotPolicy> = Api::namespaced(ctx.client.clone(), cfg_ns);
    let config = cfg_api.get_opt(&policy_ref.name).await?.ok_or_else(|| {
        Error::MissingDependency(format!("SnapshotPolicy {cfg_ns}/{}", policy_ref.name))
    })?;

    let repo_ref = kopiur_api::snapshot::effective_repository_ref(backup, &config.spec, cfg_ns)
        .map_err(|e| Error::Validation(e.to_string()))?;
    // Honor `repository.kind`: namespaced `Repository` (cross-ns via
    // `ref.namespace`, defaulting to the config's namespace) vs. cluster-scoped
    // `ClusterRepository` (`Api::all`). The discriminated kind is matched
    // exhaustively in the resolver (ADR §5.5).
    let repo = io::resolve_repository_ref(
        &ctx.client,
        &repo_ref,
        cfg_ns,
        ctx.operator_namespace.as_deref(),
    )
    .await?;
    Ok((config, repo_ref, repo))
}

/// Store-backed [`resolve_recipe`] for the **launch/pin** callers only (#382
/// M2): the policy comes from the [`crate::io::fetch_policy`] kernel (one
/// clone from the store `Arc` keeps the owned return type) and the repository
/// from [`crate::io::resolve_repository_ref_cached`] — a store hit costs zero
/// GETs; a miss/cold store is live-confirmed, so behavior (including the
/// `MissingDependency` shapes) is identical to the live original.
///
/// **Must NOT be used by deletion/finalizer/breaker paths** (audit C7):
/// [`resolve_repo_for_deletion`] — and through it every finalizer caller that
/// feeds the mass-deletion breaker (`mass_deletion_ack`, `deletionProtection`)
/// — keeps calling the live [`resolve_recipe`], because the ack-drain trigger
/// fires from the Snapshot controller's watch stream and a cached repository
/// annotation read would regress an ack release from immediate to minutes.
pub(super) async fn resolve_recipe_cached(
    ctx: &Context,
    backup: &Snapshot,
    namespace: &str,
) -> Result<(SnapshotPolicy, RepositoryRef, ResolvedRepository)> {
    let policy_ref = backup
        .spec
        .policy_ref
        .as_ref()
        .ok_or_else(|| Error::Invariant("produced Snapshot has no policyRef".into()))?;
    let cfg_ns = policy_ref.namespace.as_deref().unwrap_or(namespace);
    let config = io::fetch_policy(ctx, cfg_ns, &policy_ref.name)
        .await?
        .ok_or_else(|| {
            Error::MissingDependency(format!("SnapshotPolicy {cfg_ns}/{}", policy_ref.name))
        })?;
    let config = (*config).clone();

    let repo_ref = kopiur_api::snapshot::effective_repository_ref(backup, &config.spec, cfg_ns)
        .map_err(|e| Error::Validation(e.to_string()))?;
    // Tenancy (#677): the policy may have been admitted before its
    // ClusterRepository existed; its namespace is the consumer.
    io::ensure_consumer_tenancy(ctx, &repo_ref, cfg_ns).await?;
    io::ensure_policy_fits_repository(ctx, &config.spec, &repo_ref, cfg_ns).await?;
    let repo = io::resolve_repository_ref_cached(ctx, &repo_ref, cfg_ns).await?;
    Ok((config, repo_ref, repo))
}
