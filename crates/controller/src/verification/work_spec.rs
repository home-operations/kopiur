//! The verify mover work spec and its deep-verify scratch volume.

use crate::consts::API_VERSION;
use crate::error::Result;
use crate::io::{self, ResolvedRepository};
use crate::jobs::{CacheVolume, DEEP_SCRATCH_PATH};
use crate::snapshot::backend_to_repository_connect;
use kopiur_api::common::ScratchDefaults;
use kopiur_api::{SnapshotPolicy, Verification};
use kopiur_mover::workspec::{
    DeepVerify, MoverOptions, MoverWorkSpec, Operation, QuickVerify, ResolvedIdentity, TargetRef,
    VerifyOp, VerifyTier,
};

use super::VerifyTierKind;

/// Build the verify mover work spec for a tier. Pure (no IO) so the tier→work-spec
/// mapping is unit-testable; the identity is the recipe's resolved source identity
/// so the deep tier restores the right snapshot.
///
/// `repository_key` is `Some(normalized repo key)` for a multi-repo policy's
/// per-repo run (metadata + the old-wire stamp fallback). `stamp_key` is the
/// `status.verificationStamps` key this run owns ([`stamp_key`](super::stamp_key)): the mover
/// then stamps that entry (a map-key merge, so concurrent cells never clobber)
/// instead of the flat `lastVerified`. `None` keeps the single-repo
/// single-member wire byte-identical.
///
/// `source_path` is the member's DERIVED kopia source path (#456), used
/// VERBATIM as the identity's path. Fallible: a policy whose CEL identity
/// cannot be resolved now PARKS with `Error::Validation` instead of silently
/// verifying a pathless sentinel that matches nothing and exits 0.
#[allow(clippy::too_many_arguments)]
pub fn build_verify_work_spec(
    config: &SnapshotPolicy,
    repo: &ResolvedRepository,
    namespace: &str,
    policy_name: &str,
    verification: &Verification,
    tier: VerifyTierKind,
    repository_key: Option<String>,
    source_path: Option<&str>,
    stamp_key: Option<String>,
) -> Result<MoverWorkSpec> {
    let tier = match tier {
        // M3 (issue #216 category sweep): quick.parallel/fileParallelism/
        // fileQueueLength/maxErrors were dormant plumbing — the workspec and kopia
        // client already supported them, but this arm hardcoded `None`, silently
        // dropping any value the user set on `verification.quick`.
        VerifyTierKind::Quick => VerifyTier::Quick(QuickVerify {
            verify_files_percent: verification.verify_files_percent,
            max_errors: verification.quick.as_ref().and_then(|q| q.max_errors),
            parallel: verification.quick.as_ref().and_then(|q| q.parallel),
            file_parallelism: verification.quick.as_ref().and_then(|q| q.file_parallelism),
            file_queue_length: verification
                .quick
                .as_ref()
                .and_then(|q| q.file_queue_length),
        }),
        VerifyTierKind::Deep => VerifyTier::Deep(DeepVerify {
            scratch_path: DEEP_SCRATCH_PATH.to_string(),
            // The mover resolves the latest snapshot for the identity itself.
            snapshot_id: None,
            parallel: verification.deep.as_ref().and_then(|d| d.parallel),
        }),
    };
    // The member's identity, so BOTH tiers scope to the right kopia source: the
    // deep tier restores that member's newest snapshot, and the quick tier's
    // `--sources` filter actually matches manifests instead of falling through
    // to a relative path and exiting 0 on zero of them (#456).
    let identity = verify_identity_for(config, namespace, repo, source_path)?;
    Ok(MoverWorkSpec {
        version: 1,
        operation: Operation::Verify(VerifyOp {
            tier,
            success_expr: verification.success_expr.clone(),
            repository_key,
            stamp_key,
        }),
        identity,
        repository: backend_to_repository_connect(&repo.backend, repo.ca_bundle_pem.clone())?,
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "SnapshotPolicy".to_string(),
            name: policy_name.to_string(),
            namespace: namespace.to_string(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache: {
            // #613: budgets fit the (always per-run) verify cache volume — the same
            // `verify_cache_volume` the Job mounts.
            let effective = crate::cache::effective_cache(
                repo,
                config.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
            );
            let volume = crate::cache::verify_cache_volume(effective.as_ref());
            crate::cache::cache_tuning(
                effective.as_ref(),
                crate::cache::configured_capacity(&volume),
            )?
        },
        throttle: io::throttle_spec(repo.mover_defaults.as_ref()),
    })
}

/// Resolve the deep-verify scratch volume from the **effective** scratch config
/// (`moverDefaults.scratch` overlaid by `verification.deep`, via
/// [`crate::cache::effective_scratch`]). Mirrors [`crate::cache::resolve_cache_volume`]'s
/// capacity gate: a sized `capacity` provisions a fresh generic ephemeral volume (a
/// PVC bound to the pod's lifetime, auto-GC'd, honoring `storageClassName`); an unset
/// `capacity` falls back to an `emptyDir` (node-ephemeral, zero-config, writable by
/// the non-root mover via the pod's `fsGroup`). Never `Pvc` — scratch is discarded
/// after each run, so a persistent PVC would be wrong. Pure (no IO): unlike the
/// cache there is no owned PVC to provision, so this is unit-testable directly.
pub(super) fn scratch_volume(effective: Option<&ScratchDefaults>) -> CacheVolume {
    match effective.and_then(|s| s.capacity.clone()) {
        Some(capacity) => CacheVolume::Ephemeral {
            capacity,
            storage_class: effective.and_then(|s| s.storage_class_name.clone()),
        },
        None => CacheVolume::EmptyDir,
    }
}

/// Whether a policy's deep-verify scratch `storageClassName` is a silent no-op
/// (set, but with no effective `capacity`, so scratch is an `emptyDir` — which has
/// no StorageClass), with the actionable message to surface. Computed from the
/// **merged** `moverDefaults.scratch` + `verification.deep`
/// (via [`crate::cache::effective_scratch`]). `None` when the policy has no
/// `verification.deep` (nothing to report); `Some { ignored: false }` is the normal
/// consistent state (so the condition self-clears `True`→`False` once a capacity is
/// added — never an orphaned `True`).
pub struct ScratchStorageClassState {
    /// `true` ⇒ the storageClass is being ignored (no-op); `false` ⇒ honored/consistent.
    pub ignored: bool,
    /// Human-/machine-actionable message for the condition + Warning Event.
    pub message: String,
}

/// See [`ScratchStorageClassState`].
pub fn scratch_storage_class_state(
    repo: &ResolvedRepository,
    verification: &Verification,
) -> Option<ScratchStorageClassState> {
    let deep = verification.deep.as_ref()?;
    let effective = crate::cache::effective_scratch(repo, deep);
    let storage_class = effective
        .as_ref()
        .and_then(|s| s.storage_class_name.clone());
    let has_capacity = effective
        .as_ref()
        .and_then(|s| s.capacity.as_ref())
        .is_some();
    Some(match (storage_class, has_capacity) {
        (Some(sc), false) => ScratchStorageClassState {
            ignored: true,
            message: format!(
                "deep-verify scratch storageClassName '{sc}' is ignored without a capacity. \
                 Fix: set verification.deep.capacity or moverDefaults.scratch.capacity"
            ),
        },
        _ => ScratchStorageClassState {
            ignored: false,
            message: "deep-verify scratch volume configuration is consistent".to_string(),
        },
    })
}

/// Resolve the identity for ONE verify cell, reusing the SAME kernel entry point
/// the #443 restore fan-out uses ([`crate::snapshot_policy::config_identity_for_path`]).
///
/// `path: Some(_)` is the member's derived kopia source path, fed in as a
/// `sourcePathOverride` so the identity kernel uses it VERBATIM instead of
/// re-deriving `/pvc/<name>` from the FIRST source's PVC name — which for a
/// `pvcSelector` policy derived nothing at all, leaving the pathless
/// `user@host:` filter behind #456.
///
/// `path: None` is the pre-#456 shape, byte-for-byte: the governing source's
/// own `pvc`/`nfs`/`sourcePathOverride`, and a PATHLESS identity for a
/// zero-source legacy policy (`config_identity_for_path`'s `/data` fallback
/// only applies when the policy HAS sources, which is the same fallback the
/// backup mover takes).
///
/// **Two documented behaviour changes** relative to the old `verify_identity`:
///
/// 1. A policy that has sources but derives no path resolves `/data` rather
///    than `""` — the path the BACKUP actually recorded it under.
/// 2. A failed identity resolution (a CEL `usernameExpr`/`hostnameExpr` that
///    cannot render) now PROPAGATES as `Error::Validation` and parks the
///    policy. It used to be masked as a `kopiur-verify@<ns>:` sentinel with an
///    empty path, i.e. a run that verified nothing and reported success.
pub(super) fn verify_identity_for(
    config: &SnapshotPolicy,
    namespace: &str,
    repo: &ResolvedRepository,
    path: Option<&str>,
) -> Result<ResolvedIdentity> {
    // The path reaches `IdentityInputs` through ONE derivation (#451):
    // `config_identity_for_path` prefers the caller's `path` and otherwise falls
    // back to `expand::identity_source_path`. Nothing here re-derives it from
    // `first.pvc` / `first.nfs` / `first.source_path_override`.
    //
    // That matters most for a `stream` policy, which the inline chain resolved to
    // the EMPTY path: kopia reads `user@host:` as a RELATIVE filesystem path,
    // matches no manifests, and the quick tier exits 0 — a verification that
    // passes by looking at nothing. It now verifies `/stream/<fileName>`, the path
    // the backup actually recorded.
    let r = crate::snapshot_policy::config_identity_for_path(
        config,
        namespace,
        repo.identity_defaults.as_ref(),
        path,
    )?;
    Ok(ResolvedIdentity {
        username: r.username,
        hostname: r.hostname,
        source_path: r.source_path.unwrap_or_default(),
    })
}
