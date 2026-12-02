//! The [`RestoreArgs`] → [`RestoreRequest`] conversion: target, options, and
//! the flag-combination checks clap cannot express.

use kopiur_api::common::{ObjectRef, RepositoryRef};
use kopiur_api::restore::{
    FromPolicy, IdentitySource, PathSelection, PvcTemplate, RestoreOptions, RestorePolicy,
};
use kopiur_api::{PopulatorTarget, RestoreSource, RestoreTarget};
use kopiur_ops::actions::restore::RestoreRequest;

use super::{RestoreArgs, failure_policy_from};
use crate::error::CliError;

impl TryFrom<&RestoreArgs> for RestoreRequest {
    type Error = CliError;

    /// Fallible only through [`restore_target_from_args`]. The SOURCE arm stays
    /// total-by-parse: clap's `source` `ArgGroup` is `required(true)` and
    /// mutually exclusive, and every [`RestoreSource`] has a flag. The TARGET
    /// arm does not get that luxury — `RestoreTarget::StreamExec` (#451) has no
    /// flag, so the target mapping refuses by name instead of `unreachable!`.
    fn try_from(args: &RestoreArgs) -> Result<Self, Self::Error> {
        let source = match (&args.from_snapshot, &args.from_policy, &args.identity) {
            (Some(snapshot), None, None) => RestoreSource::SnapshotRef(ObjectRef {
                name: snapshot.clone(),
                namespace: args.snapshot_namespace.clone(),
            }),
            (None, Some(policy), None) => RestoreSource::FromPolicy(FromPolicy {
                name: policy.clone(),
                namespace: args.policy_namespace.clone(),
                as_of: args.as_of.clone(),
                offset: args.offset.unwrap_or(0),
                // The per-PVC path override (#443): `--source-path`, fromPolicy
                // only (clap rejects it beside any other source at parse time).
                source_path: args.source_path.clone(),
            }),
            (None, None, Some(identity)) => RestoreSource::Identity(IdentitySource {
                username: identity.username.clone(),
                hostname: identity.hostname.clone(),
                source_path: identity.source_path.clone(),
                snapshot_id: args.snapshot_id.clone(),
                as_of: args.as_of.clone(),
                offset: args.offset,
            }),
            _ => unreachable!("clap group enforces exactly one source"),
        };

        let target = restore_target_from_args(args)?;

        let repository = args.repository.as_ref().map(|name| RepositoryRef {
            kind: args.repository_kind.into(),
            name: name.clone(),
            namespace: args.repository_namespace.clone(),
        });

        let policy = if args.on_missing_snapshot.is_some() || args.wait_timeout.is_some() {
            Some(RestorePolicy {
                on_missing_snapshot: args.on_missing_snapshot.map(Into::into),
                wait_timeout: args.wait_timeout.clone(),
                // Repository-outage retry is set in the manifest, not by a flag.
                on_repository_unavailable: None,
                repository_retry: None,
            })
        } else {
            None
        };

        Ok(RestoreRequest {
            source,
            target,
            repository,
            options: restore_options_from_args(args),
            selection: (!args.paths.is_empty()).then(|| PathSelection {
                paths: args.paths.clone(),
            }),
            policy,
            credential_projection: args.credential_projection,
            failure_policy: failure_policy_from(
                args.backoff_limit,
                args.active_deadline_seconds,
                args.pod_startup_deadline_seconds,
            ),
            name: args.name.clone(),
        })
    }
}

/// **Pure.** Map the target flags onto exactly one [`RestoreTarget`].
///
/// Total, with no `_` arm and no `unreachable!`. clap's `target` ArgGroup is
/// `required(true)` and mutually exclusive, so the refusing arm should be dead —
/// but "should be" is not a type, and this is the CLI's user-facing entry point:
/// a regression in the group wiring would turn a mistyped flag into a panicked
/// binary with a backtrace instead of a sentence telling the user which flags
/// exist. The refusal also carries the one target the CLI genuinely cannot build,
/// `streamExec`, so a user looking for it is pointed at the manifest rather than
/// left to conclude the feature is missing.
///
/// [`RestoreTarget`] has a fourth variant this function never produces. That gap
/// is deliberate and pinned by `cli_builds_every_restore_target_it_supports`,
/// which matches the enum exhaustively — so a fifth variant has to decide whether
/// the CLI grows a flag for it or joins the manifest-only list.
pub(super) fn restore_target_from_args(args: &RestoreArgs) -> Result<RestoreTarget, CliError> {
    match (&args.to_pvc, &args.create_pvc, args.populator) {
        (Some(existing), None, false) => Ok(RestoreTarget::PvcRef(ObjectRef {
            name: existing.clone(),
            namespace: None,
        })),
        (None, Some(create), false) => Ok(RestoreTarget::Pvc(PvcTemplate {
            name: create.clone(),
            storage_class_name: args.storage_class.clone(),
            capacity: args.size.clone(),
            access_modes: args.access_modes.clone(),
        })),
        (None, None, true) => Ok(RestoreTarget::Populator(PopulatorTarget {})),
        // Every remaining combination, spelled out rather than `_`: none given,
        // or more than one.
        (None, None, false)
        | (Some(_), Some(_), _)
        | (Some(_), None, true)
        | (None, Some(_), true) => Err(CliError::UnresolvedRestoreTarget {
            given: target_flags_given(args),
        }),
    }
}

/// The target flags actually present, for [`CliError::UnresolvedRestoreTarget`]'s
/// message. Pure; `none` rather than an empty list so the sentence still reads.
pub(super) fn target_flags_given(args: &RestoreArgs) -> String {
    let given: Vec<&str> = [
        ("--to-pvc", args.to_pvc.is_some()),
        ("--create-pvc", args.create_pvc.is_some()),
        ("--populator", args.populator),
    ]
    .into_iter()
    .filter_map(|(flag, present)| present.then_some(flag))
    .collect();
    if given.is_empty() {
        "none".to_string()
    } else {
        given.join(", ")
    }
}

/// Build `spec.options` from the parsed flags, or `None` when nothing was set
/// (so a bare restore carries no optional noise on the wire). Split out of the
/// conversion so its 13-flag "is anything set" check doesn't compound that
/// function's cognitive complexity with the source/target dispatch.
pub(super) fn restore_options_from_args(args: &RestoreArgs) -> Option<RestoreOptions> {
    let anything_set = args.enable_file_deletion
        || args.ignore_permission_errors.is_some()
        || args.write_files_atomically.is_some()
        || args.parallel.is_some()
        || args.write_sparse_files.is_some()
        || args.skip_owners.is_some()
        || args.skip_permissions.is_some()
        || args.skip_times.is_some()
        || args.overwrite_files.is_some()
        || args.overwrite_directories.is_some()
        || args.overwrite_symlinks.is_some()
        || args.ignore_errors.is_some()
        || args.skip_existing.is_some();
    anything_set.then_some(RestoreOptions {
        enable_file_deletion: args.enable_file_deletion,
        ignore_permission_errors: args.ignore_permission_errors,
        write_files_atomically: args.write_files_atomically,
        parallel: args.parallel,
        write_sparse_files: args.write_sparse_files,
        skip_owners: args.skip_owners,
        skip_permissions: args.skip_permissions,
        skip_times: args.skip_times,
        overwrite_files: args.overwrite_files,
        overwrite_directories: args.overwrite_directories,
        overwrite_symlinks: args.overwrite_symlinks,
        ignore_errors: args.ignore_errors,
        skip_existing: args.skip_existing,
    })
}
