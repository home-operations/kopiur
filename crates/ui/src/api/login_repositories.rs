//! The repositories that record snapshots under a shared kopia server login, read
//! as the caller. The rules are [`kopiur_ops::snapshots::LoginRepositories`]'s,
//! shared with `kubectl kopiur`.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::StreamExt as _;

use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_api::{ClusterRepository, Repository};
use kopiur_ops::OpsError;
use kopiur_ops::snapshots::LoginRepositories;

use crate::auth::identity::Identity;
use crate::cache::Source;

/// How many repositories are read at once for one request.
const REPOSITORY_GET_CONCURRENCY: usize = 8;

/// Read each of `wanted`, which must carry its namespace, a few at a time. Pass only
/// what the response shows: with the cache off each is a request to the API server.
///
/// They only decide how an identity is worded, so one that is gone, or that the
/// caller may not read, is left out: the recorded identity is then shown, which is
/// always true.
pub async fn load(
    source: &Source,
    id: &Identity,
    client: &kube::Client,
    wanted: &BTreeMap<String, RepositoryRef>,
) -> LoginRepositories {
    // Owned, for the reason `SarCache::visible_namespaces` gives.
    let wanted: Vec<(String, RepositoryRef)> =
        wanted.iter().map(|(k, r)| (k.clone(), r.clone())).collect();
    let read: Vec<Read> = futures::stream::iter(wanted)
        .map(|(key, r)| async move {
            match get(source, id, client, &r).await {
                Ok(repository) => repository,
                Err(error) => {
                    tracing::debug!(
                        repository = %key, %error,
                        "showing recorded identities as they are"
                    );
                    None
                }
            }
        })
        .buffer_unordered(REPOSITORY_GET_CONCURRENCY)
        .filter_map(std::future::ready)
        .collect()
        .await;
    let mut found = LoginRepositories::default();
    for repository in &read {
        found.add(match repository {
            Read::Namespaced(r) => (&**r).into(),
            Read::Cluster(r) => (&**r).into(),
        });
    }
    found
}

/// A repository of either kind, as [`Source::get`] hands it out.
enum Read {
    Namespaced(Arc<Repository>),
    Cluster(Arc<ClusterRepository>),
}

async fn get(
    source: &Source,
    id: &Identity,
    client: &kube::Client,
    r: &RepositoryRef,
) -> Result<Option<Read>, OpsError> {
    Ok(match r.kind {
        RepositoryKind::Repository => source
            .get::<Repository>(id, client, r.namespace.as_deref(), &r.name)
            .await?
            .map(Read::Namespaced),
        RepositoryKind::ClusterRepository => source
            .get::<ClusterRepository>(id, client, None, &r.name)
            .await?
            .map(Read::Cluster),
    })
}
