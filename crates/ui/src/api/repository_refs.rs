//! Whether the repository a reference names exists, as far as this caller can
//! tell.
//!
//! "Not in my list" is not "does not exist". A policy in `media` may name a
//! repository in `infra`, which a `?namespace=media` list never reads and a
//! caller restricted to `media` may not list. Doctor makes the same distinction
//! for replications. One answer here, so the overview, the policy rows and the
//! graph cannot disagree about it.

use std::collections::BTreeSet;
use std::sync::Arc;

use futures::StreamExt as _;

use kopiur_api::common::{RepositoryKind, RepositoryRef, repo_key};
use kopiur_api::repository::AnyRepository;
use kopiur_api::snapshot_policy::repository_refs;
use kopiur_api::{ClusterRepository, Repository, SnapshotPolicy};
use kopiur_ops::{OpsError, OpsErrorKind};

use crate::api::problem::ApiError;
use crate::auth::identity::Identity;
use crate::cache::Source;
use crate::cache::authz::Visibility;

/// How many referenced namespaces are listed at once for one request.
const NAMESPACE_LIST_CONCURRENCY: usize = 4;

/// What the caller's lists say about one referenced repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefPresence {
    /// It is in the list.
    Listed,
    /// The list covered the place it would be, and it is not there.
    Missing,
    /// The list did not cover the place it would be, so nothing is known.
    NotVisible,
}

/// The repositories a request listed, and how far those lists reached.
#[derive(Debug, Clone)]
pub struct ListedRepositories {
    /// The [`repo_key`] of every repository listed.
    keys: BTreeSet<String>,
    /// Where the `Repository` list reached.
    namespaced: Visibility,
    /// Where the `ClusterRepository` list reached: everything, or nothing.
    cluster: Visibility,
}

/// Nothing at all: the reach of a list that was refused.
fn nowhere() -> Visibility {
    Visibility::Namespaces(BTreeSet::new())
}

impl ListedRepositories {
    /// **Pure.** The index over lists whose reach is already known.
    pub fn new(
        repositories: &[Arc<Repository>],
        namespaced: Visibility,
        cluster_repositories: &[Arc<ClusterRepository>],
        cluster: Visibility,
    ) -> Self {
        let keys = repositories
            .iter()
            .map(|r| AnyRepository::from(&**r).key())
            .chain(
                cluster_repositories
                    .iter()
                    .map(|r| AnyRepository::from(&**r).key()),
            )
            .collect();
        Self {
            keys,
            namespaced,
            cluster,
        }
    }

    /// The index over what one request listed, widened to where the references
    /// in hand point (`asked`): each of those namespaces the list did not reach
    /// is listed too, if the caller may. So a policy gets the same answer from a
    /// `?namespace=` view, its own page and the whole fleet. `None` is a list
    /// that did not answer, which covered nothing.
    ///
    /// # Errors
    ///
    /// [`OpsError`] when the access review of the request's own lists failed.
    pub async fn covering(
        source: &Source,
        id: &Identity,
        client: &kube::Client,
        namespace: Option<&str>,
        repositories: Option<&[Arc<Repository>]>,
        cluster_repositories: Option<&[Arc<ClusterRepository>]>,
        asked: &BTreeSet<String>,
    ) -> Result<Self, OpsError> {
        let namespaced = match repositories {
            Some(_) => {
                source
                    .list_coverage::<Repository>(id, namespace, asked)
                    .await?
            }
            None => nowhere(),
        };
        let cluster = match cluster_repositories {
            Some(_) => {
                source
                    .list_coverage::<ClusterRepository>(id, None, &BTreeSet::new())
                    .await?
            }
            None => nowhere(),
        };
        let mut listed = Self::new(
            repositories.unwrap_or_default(),
            namespaced,
            cluster_repositories.unwrap_or_default(),
            cluster,
        );
        listed.widen(source, id, client, asked).await;
        Ok(listed)
    }

    /// List the namespaces in `asked` that are not covered yet, a few at a time.
    ///
    /// These lists are context for the page, not its content. One that is
    /// refused leaves its namespace uncovered, and so does one that breaks, with
    /// a warning in the log: a repository there is then not visible, which is
    /// true, and the rest of the page still answers.
    async fn widen(
        &mut self,
        source: &Source,
        id: &Identity,
        client: &kube::Client,
        asked: &BTreeSet<String>,
    ) {
        let Visibility::Namespaces(seen) = &mut self.namespaced else {
            return;
        };
        // Owned, for the reason `SarCache::visible_namespaces` gives.
        let uncovered: Vec<String> = asked.difference(seen).cloned().collect();
        let listed: Vec<(String, Vec<Arc<Repository>>)> = futures::stream::iter(uncovered)
            .map(|ns| async move {
                match listed_or_refused(source.list::<Repository>(id, client, Some(&ns)).await) {
                    Ok(there) => there.map(|there| (ns, there)),
                    Err(error) => {
                        tracing::warn!(
                            namespace = %ns,
                            %error,
                            "could not list the repositories of a referenced namespace; \
                             showing them as not visible"
                        );
                        None
                    }
                }
            })
            .buffer_unordered(NAMESPACE_LIST_CONCURRENCY)
            .filter_map(std::future::ready)
            .collect()
            .await;
        for (ns, there) in listed {
            let keys = there.iter().map(|r| AnyRepository::from(&**r).key());
            self.keys.extend(keys);
            seen.insert(ns);
        }
    }

    /// **Pure.** What is known about the repository `r` names. `owner_ns` is the
    /// referring object's namespace, which an absent `r.namespace` means.
    pub fn presence(&self, r: &RepositoryRef, owner_ns: &str) -> RefPresence {
        if self.keys.contains(&repo_key(r, owner_ns)) {
            return RefPresence::Listed;
        }
        let namespace = r.namespace.as_deref().unwrap_or(owner_ns);
        let covered = match (r.kind, &self.namespaced, &self.cluster) {
            // An empty namespace is nowhere, so no list can have covered it.
            (RepositoryKind::Repository, _, _) if namespace.is_empty() => false,
            (RepositoryKind::Repository, Visibility::All, _)
            | (RepositoryKind::ClusterRepository, _, Visibility::All) => true,
            (RepositoryKind::Repository, Visibility::Namespaces(seen), _) => {
                seen.contains(namespace)
            }
            (RepositoryKind::ClusterRepository, _, Visibility::Namespaces(_)) => false,
        };
        if covered {
            RefPresence::Missing
        } else {
            RefPresence::NotVisible
        }
    }

    /// **Pure.** The repositories `policy` names that do not exist, as the row
    /// displays a repository. One the caller may not see is not among them.
    pub fn missing_for(&self, policy: &SnapshotPolicy) -> Vec<String> {
        self.named_with(policy, RefPresence::Missing)
    }

    /// **Pure.** The repositories `policy` names that the caller may not see, so
    /// whether they exist is not known.
    pub fn not_visible_for(&self, policy: &SnapshotPolicy) -> Vec<String> {
        self.named_with(policy, RefPresence::NotVisible)
    }

    fn named_with(&self, policy: &SnapshotPolicy, presence: RefPresence) -> Vec<String> {
        let owner_ns = policy.metadata.namespace.as_deref().unwrap_or_default();
        repository_refs(&policy.spec)
            .filter(|r| self.presence(r, owner_ns) == presence)
            .map(|r| repo_key(r, owner_ns))
            .collect()
    }
}

/// **Pure.** The namespaces these references point into. An empty one is left
/// out: listing it would be a cluster-wide list.
pub fn referenced_namespaces<'a>(
    refs: impl IntoIterator<Item = (&'a RepositoryRef, &'a str)>,
) -> BTreeSet<String> {
    refs.into_iter()
        .filter_map(|(r, owner_ns)| match r.kind {
            RepositoryKind::Repository => Some(r.namespace.as_deref().unwrap_or(owner_ns)),
            RepositoryKind::ClusterRepository => None,
        })
        .filter(|ns| !ns.is_empty())
        .map(str::to_string)
        .collect()
}

/// **Pure.** Every repository reference in `policies`, with its owner's
/// namespace.
pub fn policy_references(
    policies: &[Arc<SnapshotPolicy>],
) -> impl Iterator<Item = (&RepositoryRef, &str)> {
    policies.iter().flat_map(|p| {
        let owner_ns = p.metadata.namespace.as_deref().unwrap_or_default();
        repository_refs(&p.spec).map(move |r| (r, owner_ns))
    })
}

/// **Pure.** `None` for a list the caller may not make, so a page that only
/// needs it for context still answers. Any other failure stays a failure.
pub fn listed_or_refused<K>(
    listed: Result<Vec<Arc<K>>, OpsError>,
) -> Result<Option<Vec<Arc<K>>>, OpsError> {
    match listed {
        Ok(items) => Ok(Some(items)),
        Err(e) if e.kind() == OpsErrorKind::Forbidden => Ok(None),
        Err(e) => Err(e),
    }
}

/// List both repository kinds for a page about `policies`.
///
/// # Errors
///
/// [`ApiError`] when a list failed for any reason but a refusal.
pub async fn load_for_policies(
    source: &Source,
    id: &Identity,
    client: &kube::Client,
    namespace: Option<&str>,
    policies: &[Arc<SnapshotPolicy>],
) -> Result<ListedRepositories, ApiError> {
    let repositories = listed_or_refused(source.list::<Repository>(id, client, namespace).await)?;
    let cluster = listed_or_refused(source.list::<ClusterRepository>(id, client, None).await)?;
    Ok(ListedRepositories::covering(
        source,
        id,
        client,
        namespace,
        repositories.as_deref(),
        cluster.as_deref(),
        &referenced_namespaces(policy_references(policies)),
    )
    .await?)
}

#[cfg(test)]
pub(crate) mod tests;
