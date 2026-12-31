//! Cluster-scope placement: where a `ClusterRepository`'s managed Maintenance
//! lands and which namespace its credential Secret is read from.

use crate::context::Context;
use crate::error::{Error, Result};
use kopiur_api::ClusterRepository;
use kopiur_api::backend::BackendRef;

/// Resolve where a `ClusterRepository`'s managed (namespaced) `Maintenance` CR
/// should live (ADR §3.7): `spec.maintenance.namespace` if set, else the
/// operator's own namespace (`KOPIUR_NAMESPACE`). `None` when neither is available —
/// `ensure_maintenance` then surfaces an actionable `MaintenanceNamespaceUnresolved`
/// condition rather than guessing.
pub(super) fn cluster_maintenance_placement(
    ctx: &Context,
    repo: &ClusterRepository,
) -> Option<String> {
    cluster_maintenance_placement_in(repo, ctx.operator_namespace.as_deref())
}

/// **Pure** core of [`cluster_maintenance_placement`], so the Maintenance
/// reconciler's tenancy exemption can recognise the managed object by the SAME
/// placement rule that created it.
pub(crate) fn cluster_maintenance_placement_in(
    repo: &ClusterRepository,
    operator_namespace: Option<&str>,
) -> Option<String> {
    repo.spec
        .maintenance
        .as_ref()
        .and_then(|m| m.namespace.clone())
        .or_else(|| operator_namespace.map(str::to_string))
}

/// Where a `ClusterRepository` says its password is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PasswordLocation<'a> {
    /// The namespace the reference names, if any.
    pub namespace: Option<&'a str>,
    /// The path of the reference in the spec, for messages.
    pub field: &'static str,
}

/// The password reference of `repo`: the repository password's for direct storage, the
/// login's for a kopia server. Answers for a spec nobody can use too, because a
/// repository that is being deleted still has to find its Jobs.
pub(super) fn password_location(repo: &ClusterRepository) -> PasswordLocation<'_> {
    let (password, field) = match repo.spec.backend.split() {
        BackendRef::Direct(_) => (
            repo.spec
                .encryption
                .as_ref()
                .map(|e| &e.password_secret_ref),
            "encryption.passwordSecretRef",
        ),
        BackendRef::Server(server) => (
            Some(&server.login.password_secret_ref),
            "backend.kopiaServer.login.passwordSecretRef",
        ),
    };
    PasswordLocation {
        namespace: password.and_then(|p| p.namespace.as_deref()),
        field,
    }
}

/// Which namespace a cluster-scoped repository reads its credential `Secret` from (and
/// therefore runs its bootstrap `Job` in): the reference's explicit `namespace` if set,
/// else the operator's own namespace (`KOPIUR_NAMESPACE`).
///
/// A `ClusterRepository` has no namespace of its own, so "absent = the referrer's
/// namespace" cannot mean anything for it. Rather than refuse the object (#232: the
/// reconcile hard-errored `passwordSecretRef.namespace is required`, contradicting the
/// field's own documentation), default to the operator namespace — the same rule
/// [`cluster_maintenance_placement`] already applies to `spec.maintenance.namespace`, and
/// the namespace where a chart install's repository Secret conventionally lives.
///
/// Only an off-chart install with no `KOPIUR_NAMESPACE` has neither, and that is a real
/// misconfiguration: refuse it with both fixes rather than guess a namespace. Pure.
pub(crate) fn cluster_secret_namespace(
    password: PasswordLocation<'_>,
    operator_namespace: Option<&str>,
) -> Result<String> {
    password
        .namespace
        .or(operator_namespace)
        .map(str::to_string)
        .ok_or_else(|| {
            let field = password.field;
            Error::Validation(format!(
                "cannot find the ClusterRepository's credential Secret: both \
                 {field}.namespace and KOPIUR_NAMESPACE are unset. Fix: set \
                 {field}.namespace, or set KOPIUR_NAMESPACE on the \
                 controller (the Helm chart does this)."
            ))
        })
}
