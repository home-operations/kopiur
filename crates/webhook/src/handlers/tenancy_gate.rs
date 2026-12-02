//! The shared consumer-side tenancy adapter and missing-referent warnings.

use kopiur_api as api;

use api::common::{RepositoryKind, RepositoryRef};

use crate::error::AdmissionError;
use crate::referent::{Referent, missing_referent_warning};
use crate::tenancy::{self, TenancyDecision, TenancyDenial};
use kube::Client;

/// How a tenancy DENIAL is worded: bare (the CR has one repository ref, so the
/// repository name alone is unambiguous) or prefixed with the spec field (two
/// refs, or a ref not at `spec.repository`).
#[derive(Clone, Copy)]
pub(super) enum DenialPrefix {
    /// [`AdmissionError::Tenancy`] — the historical single-ref wording.
    Bare,
    /// [`AdmissionError::RefTenancy`] — `"<field>: <denial>"`.
    Field,
}

/// Fold one ref's [`TenancyDecision`] into the handler outcome. Exhaustive, so a
/// new decision cannot be silently treated as allow or deny:
///
/// - `Allow` → continue.
/// - `RepoMissing` → **admit** with a missing-referent warning (issue #677); the
///   controller enforces the gate once the repository exists.
/// - `Deny` → the typed denial, worded per [`DenialPrefix`].
pub(super) fn apply_tenancy(
    decision: TenancyDecision,
    rref: &RepositoryRef,
    field: &'static str,
    prefix: DenialPrefix,
    warnings: &mut Vec<String>,
) -> Result<(), AdmissionError> {
    match decision {
        TenancyDecision::Allow => Ok(()),
        TenancyDecision::RepoMissing { .. } => {
            warnings.push(missing_referent_warning(field, &referent_label(rref, None)));
            Ok(())
        }
        TenancyDecision::Deny(denial) => Err(match prefix {
            DenialPrefix::Bare => denial.into(),
            DenialPrefix::Field => AdmissionError::RefTenancy {
                field,
                source: denial,
            },
        }),
    }
}

/// Push a missing-referent warning when `referent` is [`Referent::Missing`].
pub(super) fn note_missing<T>(
    referent: &Referent<T>,
    field: &str,
    rref: &RepositoryRef,
    consumer_namespace: Option<&str>,
    warnings: &mut Vec<String>,
) {
    if referent.is_missing() {
        warnings.push(missing_referent_warning(
            field,
            &referent_label(rref, consumer_namespace),
        ));
    }
}

/// `ClusterRepository "offsite"` / `Repository "billing/nas"` — the quoted target
/// of a missing-referent warning. A namespaced ref shows its effective namespace
/// when one is known. Kept identical across call sites so [`with_warnings`](super::response::with_warnings)'s
/// de-duplication collapses two checks reporting the same absent repository.
pub(super) fn referent_label(rref: &RepositoryRef, consumer_namespace: Option<&str>) -> String {
    match rref.kind {
        RepositoryKind::ClusterRepository => format!("ClusterRepository {:?}", rref.name),
        RepositoryKind::Repository => match rref.namespace.as_deref().or(consumer_namespace) {
            Some(ns) if !ns.is_empty() => format!("Repository {:?}", format!("{ns}/{}", rref.name)),
            _ => format!("Repository {:?}", rref.name),
        },
    }
}

// --- shared tenancy adapter -------------------------------------------------

/// Gate a consumer's `RepositoryRef` against `ClusterRepository` tenancy.
///
/// - `Repository` refs are not gated here (cross-namespace `Repository` references
///   are allowed and RBAC-gated elsewhere).
/// - `ClusterRepository` refs go through the **fail-closed** resolver
///   ([`tenancy::resolve_tenancy_inputs`]): it fetches the `ClusterRepository` + the
///   consumer namespace's labels and evaluates the gate. No client / unresolvable
///   inputs → deny.
pub(super) async fn tenancy_for(
    repo: &RepositoryRef,
    consumer_namespace: Option<&str>,
    client: Option<&Client>,
) -> TenancyDecision {
    match repo.kind {
        RepositoryKind::Repository => TenancyDecision::Allow,
        RepositoryKind::ClusterRepository => {
            // validate_repository_ref already rejected a set namespace; the consumer's
            // own namespace is what the gate is evaluated against.
            let Some(ns) = consumer_namespace else {
                return TenancyDecision::Deny(TenancyDenial::NoConsumerNamespace);
            };
            tenancy::resolve_tenancy_inputs(client, ns, &repo.name).await
        }
    }
}
