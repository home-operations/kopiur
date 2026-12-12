//! Mapping a [`RestoreBody`] onto the ops layer's [`RestoreRequest`]: source,
//! target, options and path selection.

use kopiur_api::restore::{FromPolicy, IdentitySource, PathSelection, PvcTemplate, RestoreOptions};
use kopiur_api::{ObjectRef, RestoreSource, RestoreTarget};
use kopiur_ops::actions::restore::RestoreRequest;

use kopiur_ui_model::requests::{RestoreBody, RestoreSourceBody, RestoreTargetBody};

use crate::api::problem::ApiError;

use super::extract::invalid_body;
use super::targets::repository_ref;

/// Map [`RestoreSourceBody`] onto the CRD's `RestoreSource`.
///
/// `source_path` is `RestoreBody::source_path`: a **source selector**, not a
/// subtree filter. It says which of a repository's kopia source paths to READ
/// from — the case that needs it is a multi-PVC `pvcSelector` policy, where each
/// member wrote its own `/pvc/<name>` source and the restore has to name the one
/// it wants. It does not change what gets written, and it cannot restore part of
/// a snapshot; `FromPolicy::source_path` says so in the CRD itself.
///
/// It is a property of the *source*, so where it lands depends on which source
/// this is — and one of the three has no selector at all:
///
/// * `fromPolicy` — fills [`FromPolicy::source_path`], overriding the path
///   kopiur would otherwise derive from the policy's `sourcePathStrategy`.
/// * `identity` — the variant carries its own `sourcePath` (it is a component of
///   the kopia identity being addressed); the body-level one fills it in only
///   when the variant left it unset, so the more specific value always wins.
/// * `snapshotRef` — refused. A `Snapshot` *is* one already-selected source, so
///   there is no selector to set; the CRD gives `RestoreSource::SnapshotRef` only
///   a name and a namespace. Accepting the field and dropping it would let a
///   caller believe they had picked a source when the snapshot they named had
///   already picked it for them — the CLI refuses the same combination
///   (`--source-path` is `fromPolicy`-only).
fn restore_source(
    body: &RestoreSourceBody,
    source_path: Option<&str>,
) -> Result<RestoreSource, ApiError> {
    match body {
        RestoreSourceBody::SnapshotRef { name, namespace } => {
            if source_path.is_some() {
                return Err(invalid_body(
                    "sourcePath cannot be used with a snapshotRef source. Drop sourcePath, or \
                     use a fromPolicy or identity source",
                ));
            }
            Ok(RestoreSource::SnapshotRef(ObjectRef {
                name: name.clone(),
                namespace: namespace.clone(),
            }))
        }
        RestoreSourceBody::FromPolicy {
            name,
            namespace,
            as_of,
            offset,
        } => Ok(RestoreSource::FromPolicy(FromPolicy {
            name: name.clone(),
            namespace: namespace.clone(),
            as_of: as_of.clone(),
            // The CRD's own default: 0 is the latest snapshot.
            offset: i64::from(offset.unwrap_or(0)),
            source_path: source_path.map(str::to_string),
        })),
        RestoreSourceBody::Identity {
            username,
            hostname,
            source_path: identity_path,
            snapshot_id,
        } => Ok(RestoreSource::Identity(IdentitySource {
            username: username.clone(),
            hostname: hostname.clone(),
            source_path: identity_path
                .clone()
                .or_else(|| source_path.map(str::to_string)),
            snapshot_id: snapshot_id.clone(),
            // Point-in-time selection over a raw identity is not on the UI's form
            // yet; `None` leaves the operator picking the newest match, which is
            // what an omitted field has always meant.
            as_of: None,
            offset: None,
        })),
    }
}

/// Map [`RestoreTargetBody`] onto the CRD's `RestoreTarget`.
///
/// The wire type has no populator variant on purpose: a populator restore is
/// claimed by a PVC's `dataSourceRef`, so it is authored alongside that PVC in
/// Git rather than fired from a button.
fn restore_target(body: &RestoreTargetBody) -> RestoreTarget {
    match body {
        RestoreTargetBody::PvcRef { name } => RestoreTarget::PvcRef(ObjectRef {
            name: name.clone(),
            // Always the Restore's own namespace: a restore writes into a claim
            // its mover Job can mount, and that Job runs where the Restore is.
            namespace: None,
        }),
        RestoreTargetBody::Pvc {
            name,
            storage_class_name,
            size,
        } => RestoreTarget::Pvc(PvcTemplate {
            name: name.clone(),
            storage_class_name: storage_class_name.clone(),
            capacity: Some(size.clone()),
            // Empty means "the CRD's default", which is `[ReadWriteOnce]`.
            access_modes: Vec::new(),
        }),
    }
}

/// `spec.options` for the one knob the UI exposes, or `None` when it was not set.
///
/// `RestoreBody::overwrite` is documented as "overwrite files that already exist
/// on the target", so it maps to `overwriteFiles` and nothing else — the
/// directory and symlink knobs keep kopia's defaults rather than being swept
/// along by a checkbox that never mentioned them.
fn restore_options(overwrite: Option<bool>) -> Option<RestoreOptions> {
    overwrite.map(|overwrite_files| RestoreOptions {
        overwrite_files: Some(overwrite_files),
        ..RestoreOptions::default()
    })
}

/// `spec.selection` for a partial restore (#689), or `None` when no path was
/// given — an empty list is "restore everything", never an empty selection the
/// CRD would reject. Blank entries (a trailing newline in the form) are
/// dropped; everything else is passed verbatim for the shared validator to
/// judge, so the console and the webhook can never disagree on a path.
fn restore_selection(paths: Option<&[String]>) -> Option<PathSelection> {
    let paths: Vec<String> = paths
        .unwrap_or_default()
        .iter()
        .filter(|p| !p.trim().is_empty())
        .cloned()
        .collect();
    (!paths.is_empty()).then_some(PathSelection { paths })
}

/// The full `kopiur_ops` request for one [`RestoreBody`].
pub(super) fn restore_request(body: &RestoreBody) -> Result<RestoreRequest, ApiError> {
    Ok(RestoreRequest {
        source: restore_source(&body.source, body.source_path.as_deref())?,
        target: restore_target(&body.target),
        repository: body.repository.as_ref().map(repository_ref).transpose()?,
        options: restore_options(body.overwrite),
        selection: restore_selection(body.paths.as_deref()),
        // Missing-snapshot behavior and the mover's failure controls are
        // deployment policy, not per-click choices: `None` leaves the
        // operator's defaults, exactly as a bare `kubectl kopiur restore` does.
        policy: None,
        // The caller's choice, like `kubectl kopiur restore
        // --credential-projection`: without it a restore whose repository
        // Secret lives in another namespace can never start. Unset is off.
        credential_projection: body.credential_projection.unwrap_or(false),
        failure_policy: None,
        name: body.name.clone(),
    })
}

// --- handlers ---------------------------------------------------------------
