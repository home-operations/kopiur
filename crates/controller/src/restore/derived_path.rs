//! The path to name when a derived source path matched no snapshot.

use super::*;
use kopiur_api::backend::SnapshotIdentityMode;
use kopiur_api::repository::RepositoryRoute;

/// `recorded` as the policy names it. That is what `source.fromPolicy.sourcePath`
/// takes: a path inside a login's longer one would be mapped a second time.
///
/// `None` when a login path does not decode, so that no hint repeats it. Pure.
pub(super) fn path_as_the_policy_names_it(
    route: &RepositoryRoute,
    recorded: &str,
) -> Option<String> {
    let server = match route {
        RepositoryRoute::Direct(_) => return Some(recorded.to_string()),
        RepositoryRoute::Server(server) => server,
    };
    match server.snapshot_identity() {
        SnapshotIdentityMode::PerPolicy => Some(recorded.to_string()),
        SnapshotIdentityMode::Login => kopiur_api::identity::decode_login_path(recorded)
            .map(|(_, _, path)| path.as_str().to_string()),
    }
}

/// [`path_as_the_policy_names_it`] for this restore's repository, which is read only
/// when a hint will name the path ([`derived_source_path_hint`]). When it cannot be
/// read, a path that could be a login's is left out of the hint.
pub(super) async fn derived_path_for_hint(
    ctx: &Context,
    restore: &Restore,
    recorded: Option<&str>,
) -> Option<String> {
    let recorded = recorded.filter(|p| !p.is_empty())?;
    derived_source_path_hint(&restore.spec.source, Some(recorded))?;
    let namespace = restore.namespace().unwrap_or_default();
    let route = resolve_restore_repository(ctx, restore, &namespace)
        .await
        .and_then(|repo| repo.route());
    match route {
        Ok(route) => path_as_the_policy_names_it(&route, recorded),
        Err(e) => {
            tracing::debug!(error = %e, "no repository to read the derived path back with");
            let may_be_a_logins = kopiur_api::identity::decode_login_path(recorded).is_some();
            (!may_be_a_logins).then(|| recorded.to_string())
        }
    }
}

/// The recorded path of a resolution that found no snapshot, the only one a hint
/// explains. Pure.
pub(super) fn unmatched_path(resolved: Option<&ResolvedRestore>) -> Option<&str> {
    let resolved = resolved?;
    match resolved.resolution? {
        ResolutionOutcome::NoSnapshot => resolved.identity.as_ref()?.source_path.as_deref(),
        ResolutionOutcome::Snapshot => None,
    }
}
