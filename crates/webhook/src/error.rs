//! The typed admission-denial surface (ADR §5.5, [[actionable-error-messages]]).
//!
//! Every way the webhook can deny a request is a variant of [`AdmissionError`];
//! handlers return `Result<AdmissionResponse, AdmissionError>` and
//! [`dispatch`](crate::handlers::dispatch) is the **single** `deny()` choke
//! point — a handler cannot invent an ad-hoc denial string. The `Display` of
//! each variant is the exact message the API server relays to `kubectl apply`,
//! and [`AdmissionError::reason`] gives a stable machine-readable label for
//! logs/metrics.

use kopiur_api::error::ValidationError;

use crate::tenancy::TenancyDenial;

/// Every reason the webhook denies an admission request. Exhaustive — a new
/// denial mode must be added here (and given a [`reason`](Self::reason) label)
/// before any handler can produce it.
#[derive(Debug, thiserror::Error)]
pub enum AdmissionError {
    /// The admission request carried no object at all.
    #[error("admission request carried no object to validate")]
    MissingObject,

    /// `object.data["spec"]` did not decode into the typed spec for `kind`.
    #[error("failed to decode {kind} spec: {source}")]
    SpecDecode {
        /// The CRD kind being admitted.
        kind: &'static str,
        /// The serde failure (names the offending field/value).
        #[source]
        source: serde_json::Error,
    },

    /// One or more shared-validator rejections (`kopiur_api::validate`).
    /// Display joins every message with `"; "` so the user sees all problems
    /// in one apply. Invariant: non-empty (handlers only construct it from a
    /// non-empty error vec).
    #[error("{}", join(.0))]
    Invalid(Vec<ValidationError>),

    /// A `ClusterRepository` tenancy rejection (the fail-closed family).
    #[error(transparent)]
    Tenancy(#[from] TenancyDenial),

    /// A `ClusterRepository` tenancy rejection on a CR that carries TWO
    /// repository refs (`SnapshotReplication`), prefixed with WHICH ref was
    /// denied — a bare [`TenancyDenial`] names only the repository, and when
    /// both refs are `ClusterRepository`s the user needs to know which one to
    /// fix.
    #[error("{field}: {source}")]
    RefTenancy {
        /// The spec path of the denied ref (`spec.sourceRef` / `spec.destinationRef`).
        field: &'static str,
        /// The underlying fail-closed tenancy denial.
        #[source]
        source: TenancyDenial,
    },

    /// Building the mutating JSON patch failed (an internal bug, fail closed).
    #[error("internal error building admission patch: {source}")]
    InternalPatch {
        /// The patch serialization failure.
        #[source]
        source: kube::core::admission::SerializePatchError,
    },
}

impl AdmissionError {
    /// Stable machine-readable label per denial mode, for the structured
    /// denial log (and any future per-reason metric). Exhaustive `match`, no
    /// `_ =>` (ADR §5.5).
    pub fn reason(&self) -> &'static str {
        match self {
            AdmissionError::MissingObject => "missing_object",
            AdmissionError::SpecDecode { .. } => "spec_decode",
            AdmissionError::Invalid(_) => "invalid_spec",
            AdmissionError::Tenancy(_) => "tenancy_denied",
            AdmissionError::RefTenancy { .. } => "tenancy_denied",
            AdmissionError::InternalPatch { .. } => "internal_patch",
        }
    }
}

/// Join a validation-error vec into the single user-facing rejection message
/// (every problem in one apply).
fn join(errs: &[ValidationError]) -> String {
    errs.iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Result alias for admission handlers: an allowed (possibly patched) response,
/// or the typed denial.
pub type AdmissionResult<T = kube::core::admission::AdmissionResponse> =
    std::result::Result<T, AdmissionError>;

#[cfg(test)]
mod tests;
