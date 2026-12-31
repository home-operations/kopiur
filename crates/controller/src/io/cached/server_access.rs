//! The reconcilers' half of the rules about repositories behind a kopia server.
//! Admission runs the same validators, but only when it can read the repository.

use super::*;

use kopiur_api::error::StorageOnlyConsumer;
use kopiur_api::snapshot_policy::SnapshotPolicySpec;
use kopiur_api::validate;

/// [`resolve_repository_ref_cached`] for an object that needs the storage itself.
/// A repository behind a kopia server is an
/// [`Error::ServerRepositoryRefused`] saying why `consumer` cannot use it.
pub async fn resolve_storage_repository_cached(
    ctx: &Context,
    consumer: StorageOnlyConsumer,
    repo_ref: &RepositoryRef,
    default_ns: &str,
) -> Result<ResolvedRepository> {
    match resolve_repository_ref_cached(ctx, repo_ref, default_ns).await {
        Ok(repo) => match validate::validate_storage_consumer(consumer, repo_ref, &repo.backend) {
            Ok(()) => Ok(repo),
            Err(e) => Err(Error::ServerRepositoryRefused(e)),
        },
        Err(Error::KopiaServerUnsupported(_)) => Err(Error::ServerRepositoryRefused(
            validate::storage_consumer_error(consumer, repo_ref),
        )),
        Err(e) => Err(e),
    }
}

/// Refuse a policy that asks for something its repository `repo_ref` cannot
/// honor. Reads the repository only when the policy sets such a knob; an absent
/// repository is left to the resolver to report.
pub async fn ensure_policy_fits_repository(
    ctx: &Context,
    spec: &SnapshotPolicySpec,
    repo_ref: &RepositoryRef,
    default_ns: &str,
) -> Result<()> {
    let limited = spec
        .upload
        .as_ref()
        .is_some_and(|u| u.max_parallel_snapshots.is_some());
    if !limited {
        return Ok(());
    }
    let backend = match repo_lookup(repo_ref, default_ns) {
        RepoLookup::Namespaced { namespace, name } => fetch_repository(ctx, &namespace, &name)
            .await?
            .map(|r| r.spec.backend.clone()),
        RepoLookup::Cluster { name } => fetch_cluster_repository(ctx, &name)
            .await?
            .map(|r| r.spec.backend.clone()),
    };
    match backend {
        Some(backend) => validate::validate_policy_for_repository(spec, repo_ref, &backend)
            .map_err(|e| Error::Validation(e.to_string())),
        None => Ok(()),
    }
}
