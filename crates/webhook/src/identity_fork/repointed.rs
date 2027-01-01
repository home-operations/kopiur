//! A policy edit that swaps one repository for another which records it under a
//! different name.
//!
//! The rest of the guard compares what the policy calls itself, which such an edit
//! leaves alone. But a kopia server login records every policy under its own name
//! ([`api::validate::recorded_names_change`]), so moving between it and any other
//! repository starts a new history, exactly like an identity change.
//!
//! Only a REPLACED repository counts. An added one has no history to orphan, and a
//! removed one is reported by the caller's warning. Between repositories that use
//! the policy's own name, direct storage above all, a swap stays as silent as it
//! always was.

use api::backend::Backend;
use api::common::RepositoryRef;
use api::error::{IdentityError, ValidationError};
use api::snapshot_policy::SnapshotPolicySpec;
use api::validate::recorded_names_change;
use kopiur_api as api;
use kube::Client;

use crate::handlers::resolve_source_backend;
use crate::identity_collision::repo_key;
use crate::referent::Referent;

/// What a repository swap does to the recorded names.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Repointed {
    /// Nothing was replaced, or the names stay the same.
    SameNames,
    /// `new` records the policy under another name than any repository it replaces.
    NewNames {
        /// The replaced repository's key.
        old: String,
        /// The replacing repository's key.
        new: String,
    },
    /// These repositories could not be read, and the others do not settle it.
    Unknown(Vec<String>),
}

impl Repointed {
    /// The denial for an edit without the acknowledgement.
    pub(super) fn denial(&self) -> Option<ValidationError> {
        match self {
            Self::NewNames { old, new } => Some(
                IdentityError::RecordedNamesDifferBetweenRepositories {
                    old: old.clone(),
                    new: new.clone(),
                }
                .into(),
            ),
            Self::SameNames | Self::Unknown(_) => None,
        }
    }

    /// The warning for an edit that is let through.
    pub(super) fn warning(&self) -> Option<String> {
        match self {
            Self::SameNames => None,
            Self::NewNames { old, new } => Some(format!(
                "identity change acknowledged: {new} records this policy's snapshots under \
                 another name than {old}, so they start a separate history"
            )),
            Self::Unknown(keys) => Some(format!(
                "this edit replaces a repository of a policy that already has snapshots, and \
                 {} could not be read, so kopiur cannot tell whether the snapshots are recorded \
                 under another name from now on. That is the case when either side is a kopia \
                 server with snapshotIdentity: Login; then new snapshots start a separate history",
                keys.join(", ")
            )),
        }
    }
}

/// Compare the repositories the edit replaced with the ones replacing them.
///
/// Reads nothing unless something was replaced. A missing or unreadable repository
/// (or no client) never denies, like everywhere else in this guard.
pub(super) async fn check(
    client: Option<&Client>,
    old_spec: &SnapshotPolicySpec,
    new_spec: &SnapshotPolicySpec,
    namespace: &str,
) -> Repointed {
    let removed = only_in(old_spec, new_spec, namespace);
    let added = only_in(new_spec, old_spec, namespace);
    if removed.is_empty() || added.is_empty() {
        return Repointed::SameNames;
    }
    let (removed, mut unknown) = read_all(client, &removed, namespace).await;
    let (added, unread_added) = read_all(client, &added, namespace).await;
    let every_old_known = unknown.is_empty();
    unknown.extend(unread_added);

    // An added repository continues a history if any replaced one used the same name.
    let renamed = added.iter().find(|(_, new)| {
        removed
            .iter()
            .all(|(_, old)| recorded_names_change(old, new))
    });
    match (renamed, removed.first()) {
        (Some((new, _)), Some((old, _))) if every_old_known => Repointed::NewNames {
            old: old.clone(),
            new: new.clone(),
        },
        _ if unknown.is_empty() => Repointed::SameNames,
        _ => Repointed::Unknown(unknown),
    }
}

/// The repositories `spec` names that `other` does not.
fn only_in<'a>(
    spec: &'a SnapshotPolicySpec,
    other: &SnapshotPolicySpec,
    namespace: &str,
) -> Vec<&'a RepositoryRef> {
    api::repository_refs(spec)
        .filter(|r| {
            let key = repo_key(r, namespace);
            !api::repository_refs(other).any(|o| repo_key(o, namespace) == key)
        })
        .collect()
}

/// `(key, backend)` of each repository that can be read, and the keys of the rest.
async fn read_all(
    client: Option<&Client>,
    refs: &[&RepositoryRef],
    namespace: &str,
) -> (Vec<(String, Backend)>, Vec<String>) {
    let (mut known, mut unknown) = (Vec::new(), Vec::new());
    for r in refs {
        let key = repo_key(r, namespace);
        let read = match client {
            Some(client) => resolve_source_backend(client, r, Some(namespace)).await,
            None => Referent::Missing,
        };
        match read {
            Referent::Found(backend) => known.push((key, backend)),
            Referent::Missing | Referent::Unreadable(_) => unknown.push(key),
        }
    }
    (known, unknown)
}
