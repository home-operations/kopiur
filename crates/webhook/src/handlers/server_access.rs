//! Admission checks against a referenced repository that is reached through a
//! kopia server.
//!
//! They need the repository's backend, so they are best-effort: a missing
//! repository or a failed read skips them, and the reconcilers run the same
//! validators once it can be read. An object being deleted is never refused, or
//! its finalizers could not come off.

use kopiur_api as api;

use api::common::RepositoryRef;
use api::error::{StorageOnlyConsumer, ValidationError};
use api::snapshot_policy::SnapshotPolicySpec;

use super::replication::resolve_source_backend;
use crate::error::AdmissionError;
use kube::Client;
use kube::core::DynamicObject;
use kube::core::admission::AdmissionRequest;

/// Refuse every reference whose repository is behind a kopia server, all in one
/// denial.
pub(super) async fn refuse_server_repositories(
    req: &AdmissionRequest<DynamicObject>,
    references: &[(StorageOnlyConsumer, &RepositoryRef)],
    client: Option<&Client>,
) -> Result<(), AdmissionError> {
    let (Some(client), false) = (client, is_deleting(req)) else {
        return Ok(());
    };
    let namespace = req.namespace.as_deref();
    let mut errs = Vec::new();
    for (consumer, reference) in references {
        let backend = resolve_source_backend(client, reference, namespace).await;
        errs.extend(backend.found().and_then(|b| {
            api::validate::validate_storage_consumer(*consumer, reference, &b).err()
        }));
    }
    deny_if_any(errs)
}

/// Refuse policy knobs that one of the policy's repositories cannot honor. Reads
/// the repositories only when a knob is set, so other policies cost nothing.
pub(super) async fn refuse_policy_knobs(
    req: &AdmissionRequest<DynamicObject>,
    spec: &SnapshotPolicySpec,
    client: Option<&Client>,
) -> Result<(), AdmissionError> {
    let limited = spec
        .upload
        .as_ref()
        .is_some_and(|u| u.max_parallel_snapshots.is_some());
    let (Some(client), true, false) = (client, limited, is_deleting(req)) else {
        return Ok(());
    };
    let namespace = req.namespace.as_deref();
    let mut errs = Vec::new();
    for reference in api::repository_refs(spec) {
        let backend = resolve_source_backend(client, reference, namespace).await;
        errs.extend(backend.found().and_then(|b| {
            api::validate::validate_policy_for_repository(spec, reference, &b).err()
        }));
    }
    deny_if_any(errs)
}

fn is_deleting(req: &AdmissionRequest<DynamicObject>) -> bool {
    req.object
        .as_ref()
        .is_some_and(|o| o.metadata.deletion_timestamp.is_some())
}

fn deny_if_any(errs: Vec<ValidationError>) -> Result<(), AdmissionError> {
    if errs.is_empty() {
        Ok(())
    } else {
        Err(AdmissionError::Invalid(errs))
    }
}
