//! Bootstrap through a kopia server: log in, read, list.
//!
//! Its own path rather than a branch in the direct one, because everything that one does
//! beyond this works on storage: the server's owner created the repository, runs its
//! maintenance and sets its parameters. The session here can only read, so there is no
//! way from a failed login to a create.

use kopiur_api::backend::SnapshotIdentityMode;
use kopiur_api::repository::ObservedRepositoryId;
use kopiur_kopia::KopiaClient;
use kopiur_mover::bootstrap::{BootstrapResult, RecordedAs};
use kopiur_mover::error::{MoverError, ServerRunError};
use kopiur_mover::workspec::{
    BootstrapRepositoryOp, MoverWorkSpec, RepositoryAccess, ServerConnectSpec,
};

use crate::flow::bootstrap::observe::{bootstrap_listing, prepare_catalog};
use crate::flow::connect::open_server;

/// Log in to `server` and report what the login can see.
///
/// Any failure keeps kopia's own class: an outage, an untrusted certificate and a refused
/// login each have different advice, and none says anything about whether a repository
/// exists.
pub(crate) async fn run_server_bootstrap(
    client: &KopiaClient,
    spec: &MoverWorkSpec,
    op: &BootstrapRepositoryOp,
    server: &ServerConnectSpec,
) -> BootstrapResult {
    if let Some(setting) = op.storage_setting() {
        let refused = MoverError::from(ServerRunError::SettingNeedsStorage { setting });
        return BootstrapResult::from_mover_error(&refused);
    }
    // The cache budgets are for data runs; this only reads the catalog.
    let cache = kopiur_kopia::CacheTuning::default();
    let repository = match open_server(client, server, cache, RepositoryAccess::ReadOnly).await {
        Ok(repository) => repository,
        Err(e) => return e.into_bootstrap_result(),
    };
    let session = repository.reader();
    // Only to see that a command works on the login. What it says about the repository is
    // empty: a server does not reveal the ID, the parameters or the storage.
    if let Err(e) = session.repository_status().await {
        return BootstrapResult::failed(&e);
    }
    let listing = match bootstrap_listing(session, op).await {
        Ok(listing) => listing,
        Err(result) => return *result,
    };
    let snapshot_count = listing.as_ref().map(|l| l.len() as i64);
    let recorded_as = match server.snapshot_identity {
        SnapshotIdentityMode::PerPolicy => RecordedAs::Policy,
        SnapshotIdentityMode::Login => RecordedAs::Login(&server.login),
    };
    let catalog = prepare_catalog(op, recorded_as, listing, snapshot_count);

    // The address stands in for the ID. An empty one would read as "never bootstrapped".
    let id = ObservedRepositoryId::Server(server.url.clone()).to_string();
    tracing::info!(
        repository = %spec.target_ref.name,
        server = %server.url,
        login = %server.login,
        snapshot_count,
        "logged in to the kopia server"
    );
    match catalog {
        Some(c) => BootstrapResult::ready(
            false,
            Some(id),
            snapshot_count,
            c.entries,
            c.truncated,
            c.foreign_suffix_dropped,
            None,
        )
        .with_catalog_membership(c.listed_ids, Some(c.logical_bytes)),
        None => BootstrapResult::ready(false, Some(id), snapshot_count, Vec::new(), false, 0, None),
    }
}
