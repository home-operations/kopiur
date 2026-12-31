//! Admission checks against a referenced repository that is reached through a
//! kopia server.
//!
//! They need the repository's backend, so they are best-effort: a missing
//! repository or a failed read skips them, and the reconcilers run the same
//! validators once it can be read. An object being deleted is never refused, or
//! its finalizers could not come off.

use kopiur_api as api;

use api::common::{RepositoryKind, RepositoryRef};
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

/// Refuse a policy that one of its repositories does not suit: a knob it cannot honor, or
/// a `Repository` of another namespace behind a kopia server. Reads only the repositories
/// that could be refused, so other policies cost nothing.
pub(super) async fn refuse_policy_repositories(
    req: &AdmissionRequest<DynamicObject>,
    spec: &SnapshotPolicySpec,
    client: Option<&Client>,
) -> Result<(), AdmissionError> {
    let (Some(client), false) = (client, is_deleting(req)) else {
        return Ok(());
    };
    let namespace = req.namespace.as_deref();
    let limited = api::validate::policy_needs_repository_check(spec);
    let mut errs = Vec::new();
    for reference in api::repository_refs(spec) {
        let foreign = foreign_reference(reference, namespace, namespace);
        if !limited && foreign.is_none() {
            continue;
        }
        let backend = resolve_source_backend(client, reference, namespace).await;
        let Some(backend) = backend.found() else {
            continue;
        };
        errs.extend(api::validate::validate_policy_for_repository(spec, reference, &backend).err());
        errs.extend(foreign.and_then(|(reference, consumer)| {
            api::validate::validate_credentials_namespace(&reference, &backend, consumer).err()
        }));
    }
    deny_if_any(errs)
}

/// Refuse `reference`, whose absent namespace means `base_namespace`, when it is a
/// `Repository` behind a kopia server and the run would load its credentials in another
/// namespace, `consumer_namespace`.
pub(super) async fn refuse_foreign_repository(
    req: &AdmissionRequest<DynamicObject>,
    reference: &RepositoryRef,
    base_namespace: Option<&str>,
    consumer_namespace: Option<&str>,
    client: Option<&Client>,
) -> Result<(), AdmissionError> {
    let foreign = foreign_reference(reference, base_namespace, consumer_namespace);
    let (Some(client), Some((reference, consumer)), false) = (client, foreign, is_deleting(req))
    else {
        return Ok(());
    };
    let backend = resolve_source_backend(client, &reference, base_namespace).await;
    deny_if_any(
        backend
            .found()
            .and_then(|b| {
                api::validate::validate_credentials_namespace(&reference, &b, consumer).err()
            })
            .into_iter()
            .collect(),
    )
}

/// `reference` with its namespace filled in, and the consumer's, when the two differ.
/// `None` for a `ClusterRepository`, which has no namespace to differ.
fn foreign_reference<'a>(
    reference: &RepositoryRef,
    base_namespace: Option<&str>,
    consumer_namespace: Option<&'a str>,
) -> Option<(RepositoryRef, &'a str)> {
    let consumer = consumer_namespace?;
    match reference.kind {
        RepositoryKind::ClusterRepository => None,
        RepositoryKind::Repository => {
            let namespace = reference.namespace.as_deref().or(base_namespace)?;
            (namespace != consumer).then(|| {
                let reference = RepositoryRef {
                    namespace: Some(namespace.to_string()),
                    ..reference.clone()
                };
                (reference, consumer)
            })
        }
    }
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
