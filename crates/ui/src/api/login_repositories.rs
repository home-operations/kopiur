//! The repositories that record snapshots under a shared kopia server login, read
//! as the caller. The rules are [`kopiur_ops::snapshots::LoginRepositories`]'s,
//! shared with `kubectl kopiur`.

use std::collections::BTreeMap;

use kopiur_api::common::{RepositoryKind, RepositoryRef};
use kopiur_api::{ClusterRepository, Repository};
use kopiur_ops::OpsError;
use kopiur_ops::snapshots::LoginRepositories;

use crate::auth::identity::Identity;
use crate::cache::Source;

/// Read each of `wanted`, which must carry its namespace.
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
    let mut found = LoginRepositories::default();
    for (key, r) in wanted {
        if let Err(error) = add(&mut found, source, id, client, r).await {
            tracing::debug!(repository = %key, %error, "showing recorded identities as they are");
        }
    }
    found
}

async fn add(
    found: &mut LoginRepositories,
    source: &Source,
    id: &Identity,
    client: &kube::Client,
    r: &RepositoryRef,
) -> Result<(), OpsError> {
    match r.kind {
        RepositoryKind::Repository => {
            let repo = source
                .get::<Repository>(id, client, r.namespace.as_deref(), &r.name)
                .await?;
            if let Some(repo) = repo {
                found.add((&*repo).into());
            }
        }
        RepositoryKind::ClusterRepository => {
            let repo = source
                .get::<ClusterRepository>(id, client, None, &r.name)
                .await?;
            if let Some(repo) = repo {
                found.add((&*repo).into());
            }
        }
    }
    Ok(())
}
