//! Which identity a front end shows for a snapshot.
//!
//! kopia records a snapshot under `user@host:/path`, normally the policy's own.
//! Behind a kopia server with `snapshotIdentity: Login` everything is recorded under
//! one login, with the policy's identity inside the path. There the policy's
//! identity is what a person recognizes, and the recorded one is what kopia and
//! `restore --identity` need, so both are shown.

use std::collections::BTreeMap;

use kopiur_api::Snapshot;
use kopiur_api::backend::SnapshotIdentityMode;
use kopiur_api::common::{RepositoryKind, RepositoryRef, ResolvedIdentity, repo_key};
use kopiur_api::identity::{
    RecordedLookup, decode_login_path, identity_string, policy_identity_of,
};
use kopiur_api::repository::{AnyRepository, RepositoryRoute};

use crate::browse::resolve::{get_cluster_repository, get_repository};
use crate::ctx::OpsCtx;

/// A snapshot's identity as `user@host:/path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownIdentity {
    /// What the policy calls itself, or the recorded identity where that is the
    /// same, unknown, or not Kopiur's.
    pub identity: String,
    /// The identity kopia recorded, only when it differs.
    pub recorded: Option<String>,
}

/// The repositories that record snapshots under a login, by [`repo_key`]. Empty in
/// a cluster that has none, and then every identity is shown as it is recorded.
#[derive(Debug, Clone, Default)]
pub struct LoginRepositories(BTreeMap<String, RepositoryRoute>);

impl LoginRepositories {
    /// Add `repo` if it records under a login. One whose spec cannot be read is left
    /// out: its snapshots then show what is recorded, which is always true.
    pub fn add(&mut self, repo: AnyRepository<'_>) {
        let Ok(route) = repo.route() else { return };
        let under_login = match &route {
            RepositoryRoute::Direct(_) => false,
            RepositoryRoute::Server(server) => match server.snapshot_identity() {
                SnapshotIdentityMode::Login => true,
                SnapshotIdentityMode::PerPolicy => false,
            },
        };
        if under_login {
            self.0.insert(repo.key(), route);
        }
    }

    /// What to show for a snapshot recorded as `recorded` in `repository`, a reference
    /// on an object in `owner_ns`. **Pure.**
    pub fn show(
        &self,
        repository: Option<&RepositoryRef>,
        owner_ns: &str,
        recorded: &ResolvedIdentity,
    ) -> ShownIdentity {
        let as_recorded = identity_string(recorded);
        let policys = repository
            .and_then(|r| self.0.get(&repo_key(r, owner_ns)))
            .and_then(|route| policy_identity_of(route, recorded))
            .map(|id| identity_string(&id));
        match policys {
            Some(identity) if identity != as_recorded => ShownIdentity {
                identity,
                recorded: Some(as_recorded),
            },
            Some(_) | None => ShownIdentity {
                identity: as_recorded,
                recorded: None,
            },
        }
    }

    /// The name snapshots of a policy that calls itself `policy` are recorded under in
    /// `repository`, when that is another one. `None` too for a policy without one
    /// source path, which has a recorded name per volume. **Pure.**
    pub fn recorded_name(
        &self,
        repository: &RepositoryRef,
        owner_ns: &str,
        policy: &ResolvedIdentity,
    ) -> Option<String> {
        let route = self.0.get(&repo_key(repository, owner_ns))?;
        let lookup = RecordedLookup::for_policy(route, policy).ok()?;
        Some(identity_string(&ResolvedIdentity {
            username: lookup.username().to_string(),
            hostname: lookup.hostname().to_string(),
            source_path: Some(lookup.path()?.to_string()),
        }))
    }
}

/// Whether `recorded` could hold a policy's identity in its path, so that its
/// repository is worth looking up. True for some paths Kopiur never wrote. **Pure.**
pub fn may_be_under_login(recorded: &ResolvedIdentity) -> bool {
    recorded
        .source_path
        .as_deref()
        .and_then(decode_login_path)
        .is_some()
}

/// The repositories whose route decides what [`LoginRepositories::show`] answers for
/// `snaps`, by [`repo_key`], with every namespace filled in. Empty for the paths
/// policies normally have, so an ordinary listing costs no extra read. **Pure.**
pub fn repositories_to_check<'a>(
    snaps: impl IntoIterator<Item = &'a Snapshot>,
) -> BTreeMap<String, RepositoryRef> {
    snaps
        .into_iter()
        .filter(|s| {
            s.status
                .as_ref()
                .and_then(|s| s.snapshot.as_ref())
                .is_some_and(|i| may_be_under_login(&i.identity))
        })
        .filter_map(|s| {
            let owner_ns = s.metadata.namespace.as_deref().unwrap_or_default();
            kopiur_api::snapshot::repository_ref_for(s).map(|r| absolute(&r, owner_ns))
        })
        .collect()
}

/// `r` with its namespace filled in, under its [`repo_key`]. **Pure.**
pub fn absolute(r: &RepositoryRef, owner_ns: &str) -> (String, RepositoryRef) {
    let namespace = match r.kind {
        RepositoryKind::Repository => {
            Some(r.namespace.clone().unwrap_or_else(|| owner_ns.to_string()))
        }
        RepositoryKind::ClusterRepository => None,
    };
    let absolute = RepositoryRef {
        namespace,
        ..r.clone()
    };
    (repo_key(r, owner_ns), absolute)
}

/// Fetch the repositories `snaps` need. One the caller may not read, or that is gone,
/// is left out: its snapshots show their recorded identity.
pub async fn load_login_repositories(ctx: &OpsCtx, snaps: &[Snapshot]) -> LoginRepositories {
    let mut found = LoginRepositories::default();
    for r in repositories_to_check(snaps).values() {
        let failed = match r.kind {
            RepositoryKind::Repository => {
                let ns = r.namespace.as_deref().unwrap_or_default();
                let got = get_repository(ctx, ns, &r.name).await;
                got.map(|repo| found.add((&repo).into())).err()
            }
            RepositoryKind::ClusterRepository => {
                let got = get_cluster_repository(ctx, &r.name).await;
                got.map(|repo| found.add((&repo).into())).err()
            }
        };
        if let Some(error) = failed {
            tracing::debug!(%error, repository = %r.name, "showing recorded identities as they are");
        }
    }
    found
}

#[cfg(test)]
mod tests;
