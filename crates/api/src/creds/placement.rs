//! Where a mover pod's credential Secret comes from: the one placement rule
//! every pod that loads repository credentials follows (backup, restore,
//! maintenance and browse sessions alike), so the paths cannot disagree about
//! a Secret the user put in place themselves (#893).
//!
//! A pod can only `envFrom` a Secret in its own namespace. For each credential
//! reference the rule picks one of: use it where it is, use a same-named Secret
//! the user placed in the pod's namespace, have the operator copy it there, or
//! refuse. Pure and exhaustive, so the callers `match` the same answer.

/// The decision for projecting a repository credential Secret across namespaces
/// (ADR-0005 §8). A same-namespace Secret is never a "projection"; that case is
/// [`CredsPlacement::InPlace`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionDecision {
    /// Copy the source Secret into the pod's namespace.
    Project,
    /// Do not project. Carries which gate was unmet.
    Deny(ProjectionDenyReason),
}

/// Why a cross-namespace credential projection was denied (ADR-0005 §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionDenyReason {
    /// The consumer never opted in (`credentialProjection.enabled` is false/absent).
    ConsumerNotOptedIn,
    /// The repository owner has not allowed projection
    /// (`ClusterRepository.credentialProjection.allowed` is false/absent).
    OwnerNotAllowed,
}

/// Decide whether to project a repository credential Secret into a **foreign**
/// consumer namespace (ADR-0005 §8). Fail-closed: projection requires BOTH the
/// consumer opt-in (`enabled`) AND the repository-owner allow (`allowed`). Operator
/// RBAC is the third gate, enforced at apply time (a `403` is an actionable error),
/// so it is not an input here.
///
/// [`creds_placement`] reads a consumer that did not opt in as self-managed, not
/// as a refusal: this function answers only "may the operator copy it".
pub fn projection_decision(consumer_enabled: bool, owner_allowed: bool) -> ProjectionDecision {
    match (consumer_enabled, owner_allowed) {
        (true, true) => ProjectionDecision::Project,
        (false, _) => ProjectionDecision::Deny(ProjectionDenyReason::ConsumerNotOptedIn),
        (true, false) => ProjectionDecision::Deny(ProjectionDenyReason::OwnerNotAllowed),
    }
}

/// Where one credential Secret a pod loads comes from ([`creds_placement`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredsPlacement<'a> {
    /// The Secret already lives in the pod's namespace: load it by its name.
    InPlace,
    /// The Secret lives elsewhere (or its source namespace is unknown) and the
    /// consumer did not ask the operator to copy it. The user is expected to
    /// have put a Secret of the same name in the pod's namespace themselves
    /// (for example a hand-copied `ClusterRepository` password): load that one.
    SelfManaged,
    /// The consumer opted in and the repository owner allows it: the operator
    /// copies the Secret from `source_namespace` into the pod's namespace.
    Project {
        /// Where the original lives.
        source_namespace: &'a str,
    },
    /// The consumer opted in, but the repository owner does not allow the copy
    /// ([`ProjectionDenyReason::OwnerNotAllowed`], the only gate that can deny
    /// here: a consumer that did not opt in is [`CredsPlacement::SelfManaged`]).
    /// Never quietly falls back to a self-managed Secret: the consumer asked for
    /// the copy, so the unmet gate is surfaced.
    Deny {
        /// Where the original lives.
        source_namespace: &'a str,
    },
    /// The consumer opted in, but the reference names no source namespace to
    /// copy from (a `ClusterRepository` reference that pins none).
    UnresolvedSource,
}

/// Where a pod in `job_ns` gets the credential Secret whose resolved source
/// namespace is `src_ns`. `consumer_enabled` is the consumer's
/// `credentialProjection.enabled` (pass `false` where projection cannot apply,
/// such as a Central-execution mover in the operator namespace);
/// `owner_allowed` is the `ClusterRepository`'s `credentialProjection.allowed`
/// (`false` for a namespaced `Repository`). Pure.
///
/// - same namespace: [`CredsPlacement::InPlace`], whatever the gates say;
/// - consumer not opted in: [`CredsPlacement::SelfManaged`];
/// - opted in, no source namespace: [`CredsPlacement::UnresolvedSource`];
/// - opted in, elsewhere: [`projection_decision`] picks
///   [`CredsPlacement::Project`] or [`CredsPlacement::Deny`].
pub fn creds_placement<'a>(
    src_ns: Option<&'a str>,
    job_ns: &str,
    consumer_enabled: bool,
    owner_allowed: bool,
) -> CredsPlacement<'a> {
    match src_ns {
        Some(src) if src == job_ns => CredsPlacement::InPlace,
        None if consumer_enabled => CredsPlacement::UnresolvedSource,
        None => CredsPlacement::SelfManaged,
        Some(source_namespace) => match projection_decision(consumer_enabled, owner_allowed) {
            ProjectionDecision::Project => CredsPlacement::Project { source_namespace },
            ProjectionDecision::Deny(ProjectionDenyReason::ConsumerNotOptedIn) => {
                CredsPlacement::SelfManaged
            }
            ProjectionDecision::Deny(ProjectionDenyReason::OwnerNotAllowed) => {
                CredsPlacement::Deny { source_namespace }
            }
        },
    }
}

#[cfg(test)]
mod tests;
