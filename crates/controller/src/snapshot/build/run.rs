//! The backup run's work spec: [`build_backup_run`] assembles the mover work
//! spec, the source / repository mounts and the credentials `envFrom`, plus the
//! hook-plan summary it carries and the stream (pod-exec) read off the result.

use kopiur_api::{Snapshot, SnapshotPolicy, expand::label_selector_string};
use kopiur_mover::workspec::{MoverOptions, MoverWorkSpec, Operation, SnapshotOp, TargetRef};
use kube::ResourceExt;

use crate::consts::API_VERSION;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{CredsEnvFrom, VolumeMountSpec};

use super::{mover_identity, policy_args_for, repository_connect, resolve_identity_for, tags_for};

/// Build everything a backup run needs: the work spec, the source volume mount
/// (PVC or inline NFS), the repo volume mount (filesystem only), and the
/// credentials `envFrom` entries.
pub(in crate::snapshot) type SnapshotRun<'a> = (
    MoverWorkSpec,
    Option<VolumeMountSpec>,
    Option<VolumeMountSpec>,
    Vec<CredsEnvFrom>,
);
pub(in crate::snapshot) fn build_backup_run(
    backup: &Snapshot,
    config: &SnapshotPolicy,
    repo: &ResolvedRepository,
    namespace: &str,
    _name: &str,
) -> Result<SnapshotRun<'static>> {
    let pin = backup.spec.source.as_ref();
    let identity = mover_identity(resolve_identity_for(config, namespace, repo, pin)?);

    // Which source this run covers: the pinned one for a fanned-out child of a
    // `pvcSelector` expansion, else `sources[0]` (byte-for-byte the old path).
    let eff = crate::expand::effective_source(config, pin)
        .map_err(|e| Error::Validation(e.to_string()))?;
    let source = config
        .spec
        .sources
        .get(eff.index)
        .ok_or_else(|| Error::Invariant("SnapshotPolicy has no sources".into()))?;
    let strategy = crate::expand::strategy_for(source);

    // Read-only unless the recipe opts out. kopia only reads the source, so the mount
    // is read-only by default; `readOnly: false` exists solely so the kubelet will
    // apply `fsGroup` (it skips its recursive chgrp on a read-only mount). Admission
    // rejects the combinations where that cannot work or would rewrite live data
    // unacknowledged — see `validate_source`/`validate_backup_config`.
    let read_only = eff.read_only;

    // The mover snapshots whatever is mounted at `source_path`, so the mount path
    // and the kopia source path are the same. PVC: `/pvc/<name>` by default (or
    // `/pvc/<ns>/<name>` under `sourcePathStrategy: PvcNamespacedName` for a
    // selector source); NFS: the export path by default; either overridable by
    // `sourcePathOverride`.
    // Exhaustive over the source form (no `_ =>`): a new source kind cannot compile
    // until it decides what path kopia records and what — if anything — is mounted.
    let (source_path, source_volume, stdin) = match kopiur_api::source_shape(source)
        .map_err(|e| Error::Validation(e.to_string()))?
    {
        // A stream source mounts NOTHING. `source_path` is the virtual root
        // (`/stream/<fileName>` unless overridden) that kopia records the artifact
        // under, and the bytes arrive on the mover's stdin from a pod exec.
        kopiur_api::SourceShape::Stream(stream) => {
            let path = source
                .source_path_override
                .clone()
                .unwrap_or_else(|| kopiur_api::stream_source_path(stream));
            let selector = label_selector_string(&stream.workload_exec.pod_selector);
            (
                path,
                None,
                Some(kopiur_mover::workspec::StreamExecSpec {
                    namespace: namespace.to_string(),
                    pod_selector: selector,
                    container: stream.workload_exec.container.clone(),
                    command: stream.workload_exec.command.clone(),
                    file_name: stream.file_name.clone(),
                    timeout_seconds: stream
                        .workload_exec
                        .timeout
                        .as_deref()
                        .and_then(kopiur_api::duration::parse_go_duration)
                        .map(|d| d.as_secs())
                        .unwrap_or(kopiur_api::consts::DEFAULT_STREAM_TIMEOUT_SECS),
                }),
            )
        }
        // Everything that MOUNTS something. Listed explicitly rather than `_ =>`:
        // a new source kind must decide what kopia records and what is mounted
        // before it compiles, which is the whole point of `source_shape` being an
        // enum (CLAUDE.md, "the one load-bearing idea"). The inner match is the
        // pre-existing `(pvc, nfs)` resolution, unchanged.
        kopiur_api::SourceShape::Pvc(_)
        | kopiur_api::SourceShape::PvcSelector(_)
        | kopiur_api::SourceShape::Nfs(_) => match (&eff.pvc, &source.nfs) {
            (Some(pvc), None) => {
                let path = eff
                    .kopia_source_path(strategy)
                    .unwrap_or_else(|| format!("/pvc/{}", pvc.name));
                (
                    path.clone(),
                    Some(VolumeMountSpec::pvc(pvc.name.clone(), path, read_only)),
                    None,
                )
            }
            (None, Some(nfs)) => {
                // The export's server-side path (`nfs.path`) is what the volume is
                // mounted FROM; it is NOT necessarily a valid in-container mount
                // path. An NFSv4 pseudo-root export ("/") must not be mounted at "/"
                // in the container — that mounts over the rootfs and the pod fails to
                // start. Remap a "/" target to a safe path; kopia snapshots there.
                let requested = source
                    .source_path_override
                    .clone()
                    .unwrap_or_else(|| nfs.path.clone());
                let mount_path = if requested == "/" {
                    crate::consts::NFS_SOURCE_MOUNT_PATH.to_string()
                } else {
                    requested
                };
                (
                    mount_path.clone(),
                    Some(VolumeMountSpec::nfs(
                        nfs.server.clone(),
                        nfs.path.clone(),
                        mount_path,
                        read_only,
                    )),
                    None,
                )
            }
            // A `pvcSelector` source reaches here ONLY when this Snapshot carries no
            // `spec.source` pin — i.e. someone applied a bare `policyRef` Snapshot
            // against a selector policy, or edited a `pvc:` policy into a selector
            // after its Snapshots existed (which admission never sees). Refuse with
            // the fix rather than the old `invariant violated … please report it`,
            // which is what #346 actually looked like to users.
            (None, None) if source.pvc_selector.is_some() => {
                return Err(Error::Validation(format!(
                    "SnapshotPolicy `{}` source #{} is a `pvcSelector`, but this Snapshot has no \
                     `spec.source` naming a PVC. Fix: use `kubectl kopiur snapshot now --policy \
                     {0}` or a SnapshotSchedule, which create one Snapshot per PVC.",
                    config.name_any(),
                    eff.index,
                )));
            }
            // Genuinely mutually-exclusive/empty shapes, which admission does reject.
            _ => {
                return Err(Error::Invariant(
                    "backup mover path requires exactly one of source.pvc or source.nfs".into(),
                ));
            }
        },
    };

    let route = repo.route()?;
    let credentials = route.credentials();
    let secrets = credentials.secret_refs(None);
    let creds_secrets = io::repo_creds(
        secrets.into_iter().map(|secret| secret.name).collect(),
        &credentials,
    );

    // Effective kopia cache budgets: the repository's cacheDefaults overlaid by this
    // run's effective mover.cache (ADR §3.1) — the policy's, with this Snapshot's
    // `mover.cache` merged over it (#464). These are the PER-RUN budgets
    // (`--content-cache-size-mb`/`--metadata-cache-size-mb`), scoped to this Job, so a
    // one-shot may raise them freely. The cache VOLUME is decided separately in
    // `mod.rs`'s `cache_volume_spec`, which splits it: an ephemeral volume takes this
    // same merged layer, while the cache MODE and a `Persistent` PVC's own spec stay
    // policy-owned (that claim is named per-policy and shared by every sibling
    // Snapshot).
    //
    // `effective_backup_mover` is pure, so computing it here as well as in the
    // reconciler cannot diverge from it.
    //
    // #613: the budgets resolve against the capacity of the cache volume this run
    // mounts (`cache_volume_spec`). For a `Persistent` cache the reconciler
    // re-resolves them against the LIVE claim's capacity once it has ensured it
    // (`launch`), since a pending or refused resize can leave the claim smaller.
    let recipe_mover = kopiur_api::snapshot::effective_backup_mover(&backup.spec, &config.spec);
    let volume_capacity = crate::snapshot::cache_volume_spec(repo, config, recipe_mover.as_ref())
        .and_then(|c| c.capacity);
    let cache = crate::cache::cache_tuning(
        crate::cache::effective_cache(repo, recipe_mover.as_ref().and_then(|m| m.cache.as_ref()))
            .as_ref(),
        volume_capacity.as_deref(),
    )?;
    let work_spec = MoverWorkSpec {
        version: 1,
        operation: Operation::Snapshot({
            // `snapshot create` argv flags (M4 flag sweep, issue #216; #708) —
            // NOT `policy set` knobs, so they ride here rather than
            // `policy_args_for`'s `PolicyArgsSpec`. `failFast`/`limitMb`/
            // `forceHashPercent`/`kopiaArgs.snapshotCreate` are the recipe's
            // (`SnapshotPolicy`); `description` is this run's (`Snapshot.spec`),
            // matching the recipe/invocation split.
            let recipe = kopiur_mover::workspec::RecipeCreateFlags::from_policy(&config.spec);
            SnapshotOp {
                source_path: source_path.clone(),
                stdin,
                tags: tags_for(backup, config),
                // Flattened SnapshotPolicy policy knobs → kopia `policy set` flags
                // (compression / files / errorHandling / upload / extraArgs /
                // kopiaArgs.policySet). Wired so these never stay inert
                // (ADR-0005 §13(b)/§13(f), ADR-0004 §4b).
                policy: policy_args_for(config),
                fail_fast: recipe.fail_fast,
                upload_limit_mb: recipe.upload_limit_mb,
                description: backup.spec.description.clone(),
                force_hash_percent: recipe.force_hash_percent,
                create_extra_args: recipe.extra_args,
            }
        }),
        identity,
        repository: repository_connect(repo)?,
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "Snapshot".to_string(),
            name: _name.to_string(),
            namespace: namespace.to_string(),
            claim_key: None,
        },
        // Observability only: the CONTROLLER executes hooks around this Job
        // (ADR §4.8); the summary lets the mover/work-spec show what ran.
        hook_plan: hook_plan_for(config),
        options: MoverOptions::default(),
        cache,
        // Repository-wide throttle (moverDefaults.throttle, ADR-0005 §13(e)).
        throttle: crate::io::throttle_spec(repo.mover_defaults.as_ref()),
    };

    let repo_volume = io::filesystem_repo_volume(
        &repo.backend,
        kopiur_mover::workspec::RepositoryAccess::ReadWrite,
    );

    Ok((work_spec, source_volume, repo_volume, creds_secrets))
}

/// Whether this run's work spec execs into a workload pod (a `stream` source).
///
/// Read off the WORK SPEC rather than re-derived from the policy: the work spec is
/// what the mover will actually execute, so the RBAC minted and the gate applied
/// cannot drift from what the Job does.
pub(in crate::snapshot) fn work_spec_uses_stream(
    spec: &kopiur_mover::workspec::MoverWorkSpec,
) -> bool {
    use kopiur_mover::workspec::{Operation, RestoreOutput, SnapshotInput};
    // EXHAUSTIVE over `Operation`, with no `_ =>`: this decision mints
    // `pods/exec` RBAC for the mover's ServiceAccount. A `_ => false` arm means a
    // future operation that execs into a pod compiles clean and then fails at
    // runtime with a Forbidden — or, worse, a future operation that does NOT need
    // exec silently keeps the grant because someone widened the arm above it.
    // Either way the blast radius is an RBAC escalation, so the compiler decides.
    match &spec.operation {
        Operation::Snapshot(op) => matches!(
            kopiur_mover::workspec::snapshot_input(op),
            SnapshotInput::Stream(_)
        ),
        // A `streamExec` restore target execs into a workload pod exactly as a
        // `stream` source does — read off `RestoreOutput` so the RBAC minted and
        // the Job's actual behavior come from the same resolver.
        Operation::Restore(op) | Operation::PartialRestore(op) => matches!(
            kopiur_mover::workspec::restore_output(op),
            RestoreOutput::Stream(_)
        ),
        // Repository-only work: these talk to the kopia backend and never to the
        // Kubernetes API on a workload's behalf, so none of them needs `pods/exec`.
        Operation::SnapshotDelete(_)
        | Operation::SnapshotDeleteBatch(_)
        | Operation::BootstrapRepository(_)
        | Operation::Maintenance(_)
        | Operation::SnapshotPin(_)
        | Operation::Verify(_)
        | Operation::Replicate(_)
        | Operation::BrowseSession(_)
        | Operation::SnapshotReplicate(_) => false,
    }
}

/// The hook plan summary carried on the work spec (`<index>:<form>` per hook) —
/// pure observability; execution lives in [`crate::hooks`].
fn hook_plan_for(config: &SnapshotPolicy) -> kopiur_mover::workspec::HookPlanSummary {
    let summarize = |hooks: &[kopiur_api::Hook]| {
        hooks
            .iter()
            .enumerate()
            .map(|(i, h)| format!("{i}:{}", h.kind_str()))
            .collect()
    };
    match &config.spec.hooks {
        Some(h) => kopiur_mover::workspec::HookPlanSummary {
            pre: summarize(&h.before_snapshot),
            post: summarize(&h.after_snapshot),
        },
        None => Default::default(),
    }
}
