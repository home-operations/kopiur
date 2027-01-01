//! The migrate mover work spec and its selection / copy-mode / pruning parts.

use crate::consts::API_VERSION;
use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::snapshot::backend_to_repository_connect;
use kopiur_api::SnapshotReplication;
use kopiur_api::snapshot_replication::{IdentityMatcher, PolicyCopyMode, Pruning};
use kopiur_mover::repo_meta::direct_to_repository_connect;
use kopiur_mover::workspec::{
    IdentityMatcherSpec, MirrorSourcePruningSpec, MoverOptions, MoverWorkSpec, NoPruningSpec,
    Operation, PolicyCopyModeSpec, PruningSpec, ReplicationRepositoryRef, ReplicationRetentionSpec,
    ReplicationSourceRef, ResolvedIdentity, SnapshotReplicateOp, TargetRef,
};

/// Build the snapshot-replication mover work spec. Pure (no IO) so the
/// spec → op mapping is unit-testable: connect to the SOURCE repository,
/// migrate the selection into the destination.
pub fn build_snapshot_replication_work_spec(
    repl: &SnapshotReplication,
    source: &ResolvedRepository,
    dest: &ResolvedRepository,
    namespace: &str,
    cr_name: &str,
) -> Result<MoverWorkSpec> {
    let selection = repl.spec.selection.as_ref();
    let (include, exclude) = repl.spec.selection_matchers();
    let migrate = repl.spec.migrate.clone().unwrap_or_default();
    // `snapshot migrate` has no speed flags: each side's cap must ride its own
    // kopia connection, so resolve TWO specs — the source's from the source
    // repository's `moverDefaults` and the destination's from the destination's,
    // each overlaid field-wise by that side of `spec.migrate.throttle`.
    let migrate_throttle = migrate.throttle.as_ref();
    let source_throttle = io::merged_throttle(
        source.mover_defaults.as_ref(),
        migrate_throttle.and_then(|t| t.source.as_ref()),
    );
    let destination_throttle = io::merged_throttle(
        dest.mover_defaults.as_ref(),
        migrate_throttle.and_then(|t| t.destination.as_ref()),
    );
    // #707 review: honor `mover.cache` (over the source repository's
    // `moverDefaults.cache`). TWO kopia caches share the volume — source and
    // destination are both connected — so each gets half.
    let (_, cache) = crate::cache::replication_cache(
        crate::cache::effective_cache(
            source,
            repl.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
        )
        .as_ref(),
        SNAPSHOT_REPLICATION_KOPIA_CACHES,
    )?;
    Ok(MoverWorkSpec {
        version: 1,
        operation: Operation::SnapshotReplicate(SnapshotReplicateOp {
            destination: direct_to_repository_connect(
                dest.direct()?.backend(),
                dest.ca_bundle_pem.clone(),
            ),
            destination_repository: ReplicationRepositoryRef {
                kind: repl.spec.destination_ref.kind.kind_str().to_string(),
                name: repl.spec.destination_ref.name.clone(),
                namespace: dest.repo_namespace.clone(),
                uid: dest.owner_ref.uid.clone(),
                unique_id: dest.unique_id.clone(),
            },
            source_repository: ReplicationSourceRef {
                kind: repl.spec.source_ref.kind.kind_str().to_string(),
                name: repl.spec.source_ref.name.clone(),
                namespace: source.repo_namespace.clone(),
            },
            include: include.iter().map(matcher_spec).collect(),
            exclude: exclude.iter().map(matcher_spec).collect(),
            latest_only: selection.map(|s| s.latest_only).unwrap_or(false),
            parallel: migrate.parallel,
            policies: policy_copy_mode_spec(migrate.policies),
            pruning: pruning_spec(repl.spec.pruning.as_ref()),
            destination_throttle,
        }),
        // Replication does not snapshot; a stable sentinel identity (like
        // maintenance / blob replication).
        identity: ResolvedIdentity {
            username: "kopiur-snapshot-replication".to_string(),
            hostname: namespace.to_string(),
            source_path: String::new(),
        },
        repository: backend_to_repository_connect(
            &source.backend,
            source.mode,
            source.ca_bundle_pem.clone(),
        )?,
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "SnapshotReplication".to_string(),
            name: cr_name.to_string(),
            namespace: namespace.to_string(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache,
        throttle: source_throttle,
    })
}

/// A snapshot-replication mover connects BOTH repositories, each keeping its own
/// kopia cache on the one cache volume (`srepl-source-cache` / `srepl-dest-xdg`),
/// so the cache budgets are split between them.
pub(super) const SNAPSHOT_REPLICATION_KOPIA_CACHES: std::num::NonZeroU32 =
    std::num::NonZeroU32::new(2).unwrap();

/// CRD [`IdentityMatcher`] → wire [`IdentityMatcherSpec`] (a field-for-field
/// mirror; the wire type exists so the mover contract can't drift with CRD
/// refactors).
fn matcher_spec(m: &IdentityMatcher) -> IdentityMatcherSpec {
    IdentityMatcherSpec {
        username: m.username.clone(),
        hostname: m.hostname.clone(),
        source_path: m.source_path.clone(),
    }
}

/// CRD [`PolicyCopyMode`] → wire [`PolicyCopyModeSpec`]. Exhaustive — a new
/// mode cannot compile until mapped.
pub(crate) fn policy_copy_mode_spec(mode: PolicyCopyMode) -> PolicyCopyModeSpec {
    match mode {
        PolicyCopyMode::None => PolicyCopyModeSpec::None,
        PolicyCopyMode::Copy => PolicyCopyModeSpec::Copy,
        PolicyCopyMode::CopyOverwrite => PolicyCopyModeSpec::CopyOverwrite,
    }
}

/// CRD [`Pruning`] → wire [`PruningSpec`]. Exhaustive; absent = never prune.
pub(super) fn pruning_spec(pruning: Option<&Pruning>) -> PruningSpec {
    match pruning {
        None | Some(Pruning::None(_)) => PruningSpec::None(NoPruningSpec {}),
        Some(Pruning::MirrorSource(_)) => PruningSpec::MirrorSource(MirrorSourcePruningSpec {}),
        Some(Pruning::Retention(r)) => PruningSpec::Retention(ReplicationRetentionSpec {
            keep_latest: r.keep_latest,
            keep_hourly: r.keep_hourly,
            keep_daily: r.keep_daily,
            keep_weekly: r.keep_weekly,
            keep_monthly: r.keep_monthly,
            keep_annual: r.keep_annual,
        }),
    }
}
