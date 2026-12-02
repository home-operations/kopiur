//! The exactly-one-of view over a policy's repository target(s)
//! (`spec.repository` / `spec.repositories`) and the resolvers built on it.

use super::SnapshotPolicySpec;
use crate::common::RepositoryRef;

/// The repository target(s) of a `SnapshotPolicy`, as an exactly-one-of view
/// over `spec.repository` / `spec.repositories`. Borrowed so consumers match
/// without cloning; produced by [`policy_repositories`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyRepositories<'a> {
    /// The classic single-repo shape (`spec.repository`).
    Single(&'a RepositoryRef),
    /// The multi-repository fan-out shape (`spec.repositories`, 1–8 entries).
    Multi(&'a [RepositoryRef]),
}

/// THE exactly-one-of resolver for a policy's repository target(s).
///
/// Never panics: a stored CR can carry garbage (both set, or neither — e.g. a
/// write that raced an old CRD schema), so the invalid shapes come back as
/// [`PolicyError::PolicyRepositoryExactlyOne`](crate::error::PolicyError::PolicyRepositoryExactlyOne) for the caller's defensive
/// error path rather than as an `unwrap` in a reconciler.
///
/// ```
/// use kopiur_api::snapshot_policy::{PolicyRepositories, policy_repositories};
///
/// let spec: kopiur_api::SnapshotPolicySpec = serde_json::from_value(serde_json::json!({
///     "repository": { "kind": "Repository", "name": "r" },
///     "sources": [ { "pvc": { "name": "d" } } ],
/// }))
/// .unwrap();
/// assert!(matches!(
///     policy_repositories(&spec),
///     Ok(PolicyRepositories::Single(r)) if r.name == "r"
/// ));
/// ```
pub fn policy_repositories(
    spec: &SnapshotPolicySpec,
) -> Result<PolicyRepositories<'_>, crate::error::ValidationError> {
    match (&spec.repository, spec.repositories.is_empty()) {
        (Some(single), true) => Ok(PolicyRepositories::Single(single)),
        (None, false) => Ok(PolicyRepositories::Multi(&spec.repositories)),
        (Some(_), false) => {
            Err(crate::error::PolicyError::PolicyRepositoryExactlyOne { got: "both" }.into())
        }
        (None, true) => {
            Err(crate::error::PolicyError::PolicyRepositoryExactlyOne { got: "neither" }.into())
        }
    }
}

/// The single repository a policy targets, for code paths that genuinely cannot take
/// a multi-repository policy.
///
/// The multi-repo arm returns
/// [`PolicyError::PolicySingleRepositoryRequired`](crate::error::PolicyError::PolicySingleRepositoryRequired)
/// so a consumer that needs "the one repository" fails LOUDLY instead of silently
/// picking repository #1. Multi-repo policies address per-repository work through each
/// child `Snapshot`'s `spec.repository` pin ([`crate::snapshot::effective_repository_ref`]);
/// callers that can handle both shapes should match [`policy_repositories`] instead.
/// Callers that treat multi as "no single answer" (e.g. the restore readiness gate's
/// non-fatal repository lookup) `.ok()` this deliberately.
pub fn single_repository_ref(
    spec: &SnapshotPolicySpec,
) -> Result<&RepositoryRef, crate::error::ValidationError> {
    match policy_repositories(spec)? {
        PolicyRepositories::Single(r) => Ok(r),
        PolicyRepositories::Multi(_) => {
            Err(crate::error::PolicyError::PolicySingleRepositoryRequired.into())
        }
    }
}

/// Tolerant iterator over every repository ref a policy names — whatever exists, in
/// `repository`-then-`repositories` order, no validity judgment. For any-of predicates
/// (watch mappers, repo-edit guards, tenancy loops) that must not error on a malformed CR.
pub fn repository_refs(spec: &SnapshotPolicySpec) -> impl Iterator<Item = &RepositoryRef> {
    spec.repository.iter().chain(spec.repositories.iter())
}

/// Whether this policy uses the multi-repository fan-out shape.
pub fn is_multi_repo(spec: &SnapshotPolicySpec) -> bool {
    !spec.repositories.is_empty()
}

/// The repository a `fromPolicy` restore reads, resolved from the policy's
/// repository set + the restore's optional explicit `spec.repository`.
/// **Pure** — the resolver backstop shared with the M9 webhook mirror, so the
/// two can never disagree.
///
/// - **Explicit selection** — it must be a MEMBER of the policy's repository
///   set (compared by normalized [`repo_key`](crate::common::repo_key); the
///   explicit ref resolves relative to `restore_ns`, the members relative to
///   `policy_ns`), else
///   [`ValidationError`](crate::error::RestoreError::RestoreRepositoryNotInPolicy):
///   a typo'd ref must not silently read a repository the recipe never wrote
///   to. A member ref is returned verbatim (the caller resolves it in the
///   restore's namespace, exactly as an explicit ref always has been).
/// - **No selection, single-repo** — the policy's one repository, verbatim.
/// - **No selection, multi-repo** —
///   [`RestoreError::RestoreRepositorySelectionRequired`](crate::error::RestoreError::RestoreRepositorySelectionRequired),
///   naming every valid choice; repository #1 is never guessed (the N
///   repositories are independent captures that can diverge).
pub fn select_restore_repository(
    policy: &SnapshotPolicySpec,
    policy_name: &str,
    policy_ns: &str,
    explicit: Option<&RepositoryRef>,
    restore_ns: &str,
) -> Result<RepositoryRef, crate::error::ValidationError> {
    use crate::common::repo_key;
    let repos = policy_repositories(policy)?;
    let members: Vec<&RepositoryRef> = match repos {
        PolicyRepositories::Single(r) => vec![r],
        PolicyRepositories::Multi(rs) => rs.iter().collect(),
    };
    let valid = || {
        members
            .iter()
            .map(|m| repo_key(m, policy_ns))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match explicit {
        Some(given) => {
            let given_key = repo_key(given, restore_ns);
            if members.iter().any(|m| repo_key(m, policy_ns) == given_key) {
                Ok(given.clone())
            } else {
                Err(crate::error::RestoreError::RestoreRepositoryNotInPolicy {
                    given: given_key,
                    policy: policy_name.to_string(),
                    valid: valid(),
                }
                .into())
            }
        }
        None => match repos {
            PolicyRepositories::Single(r) => Ok(r.clone()),
            PolicyRepositories::Multi(_) => Err(
                crate::error::RestoreError::RestoreRepositorySelectionRequired {
                    policy: policy_name.to_string(),
                    valid: valid(),
                }
                .into(),
            ),
        },
    }
}
