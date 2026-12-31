//! The `sync-to` mover work spec.

use crate::consts::API_VERSION;
use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::snapshot::backend_to_repository_connect;
use kopiur_api::RepositoryReplication;
use kopiur_mover::repo_meta::direct_to_repository_connect;
use kopiur_mover::workspec::{
    MoverOptions, MoverWorkSpec, Operation, ReplicateOp, ResolvedIdentity, TargetRef,
};

/// Build the replication mover work spec. Pure (no IO) so the source→destination
/// mapping is unit-testable: connect to the source repository, sync-to the
/// destination backend.
pub fn build_replication_work_spec(
    repl: &RepositoryReplication,
    repo: &ResolvedRepository,
    namespace: &str,
    cr_name: &str,
    dest_ca_bundle_pem: Option<String>,
) -> Result<MoverWorkSpec> {
    let sync = repl.spec.sync.unwrap_or_default();
    // #707 review: honor `mover.cache` (over the source repository's
    // `moverDefaults.cache`). One kopia cache: the source is connected, the
    // destination is written through its blob storage by `sync-to`.
    let (_, cache) = crate::cache::replication_cache(
        crate::cache::effective_cache(
            repo,
            repl.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
        )
        .as_ref(),
        std::num::NonZeroU32::MIN,
    )?;
    Ok(MoverWorkSpec {
        version: 1,
        operation: Operation::Replicate(ReplicateOp {
            destination: direct_to_repository_connect(&repl.spec.destination, dest_ca_bundle_pem),
            // Additive sync by default (never prune the destination automatically).
            delete_extra: sync.delete_extra,
            parallel: sync.parallel,
            must_exist: sync.must_exist,
            times: sync.times,
            update: sync.update,
            max_download_speed_bytes_per_second: sync.max_download_speed_bytes_per_second,
            max_upload_speed_bytes_per_second: sync.max_upload_speed_bytes_per_second,
        }),
        // Replication does not snapshot; a stable sentinel identity (like maintenance).
        identity: ResolvedIdentity {
            username: "kopiur-replication".to_string(),
            hostname: namespace.to_string(),
            source_path: String::new(),
        },
        repository: backend_to_repository_connect(
            &repo.backend,
            repo.mode,
            repo.ca_bundle_pem.clone(),
        )?,
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "RepositoryReplication".to_string(),
            name: cr_name.to_string(),
            namespace: namespace.to_string(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache,
        throttle: io::throttle_spec(repo.mover_defaults.as_ref()),
    })
}
