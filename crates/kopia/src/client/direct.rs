//! Connecting to and creating a repository whose storage kopia opens itself.

use super::connect::{Access, connect_args};
use super::connected::{DirectRoute, ReadSession, WriteSession};
use super::{CacheTuning, ConnectOptions, ConnectSpec, CreateOptions, KopiaClient};
use crate::error::KopiaError;

/// A read-write connection to a repository's storage: every verb this crate has.
pub type DirectClient = WriteSession<DirectRoute>;

/// A read-only connection to a repository's storage: the shared reading verbs, plus
/// those that need the storage but leave the repository unchanged.
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::DirectReadClient) -> Result<(), kopiur_kopia::KopiaError> {
/// session.repository_throttle_set(&Default::default()).await?;
/// session.maintenance_info().await?;
/// # Ok(())
/// # }
/// ```
///
/// Nothing that changes the repository compiles:
///
/// ```compile_fail,E0599
/// # async fn run(session: kopiur_kopia::DirectReadClient) {
/// let _ = session.snapshot_delete("k1").await;
/// # }
/// ```
///
/// The same call on a [`DirectClient`] compiles:
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::DirectClient) {
/// let _ = session.snapshot_delete("k1").await;
/// # }
/// ```
///
/// ```compile_fail,E0599
/// # async fn run(session: kopiur_kopia::DirectReadClient) {
/// let _ = session.maintenance_set_owner_me().await;
/// # }
/// ```
///
/// The same call on a [`DirectClient`] compiles:
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::DirectClient) {
/// let _ = session.maintenance_set_owner_me().await;
/// # }
/// ```
pub type DirectReadClient = ReadSession<DirectRoute>;

impl KopiaClient {
    /// Connect to an existing repository (`kopia repository connect <backend>`).
    /// `cache` sizes this connection's local kopia cache; pass
    /// [`CacheTuning::default`] to leave kopia's defaults.
    pub async fn repository_connect(
        &self,
        spec: &ConnectSpec,
        cache: CacheTuning,
    ) -> Result<DirectClient, KopiaError> {
        let args = connect_args(spec, cache, Access::ReadWrite, ConnectOptions::default());
        DirectClient::open(&self.runner, &args).await
    }

    /// Connect to an existing repository **read-only** (`kopia repository
    /// connect <backend> --readonly`). The read-only bit persists in kopia's
    /// client config, so every subsequent invocation on this connection is
    /// structurally unable to mutate the repository, even one that is exec'd
    /// outside this client — the connect mode for restores, browse sessions and
    /// replication sources.
    pub async fn repository_connect_readonly(
        &self,
        spec: &ConnectSpec,
        cache: CacheTuning,
    ) -> Result<DirectReadClient, KopiaError> {
        self.repository_connect_readonly_with(spec, cache, ConnectOptions::default())
            .await
    }

    /// [`Self::repository_connect_readonly`] with explicit [`ConnectOptions`]. The
    /// replication and seed movers persist their source's credentials, so that
    /// `snapshot migrate --source-config` can later read the source password from
    /// beside the config.
    pub async fn repository_connect_readonly_with(
        &self,
        spec: &ConnectSpec,
        cache: CacheTuning,
        opts: ConnectOptions,
    ) -> Result<DirectReadClient, KopiaError> {
        let args = connect_args(spec, cache, Access::ReadOnly, opts);
        DirectReadClient::open(&self.runner, &args).await
    }

    /// Create a new repository (`kopia repository create <backend>`), which also
    /// connects to it. `cache` sizes the creating connection's local cache; pass
    /// [`CacheTuning::default`] to leave kopia's defaults. `create_opts` carries the
    /// create-time-fixed knobs (encryption/splitter/hash algorithms, ECC) baked into
    /// the repository format.
    pub async fn repository_create(
        &self,
        spec: &ConnectSpec,
        cache: CacheTuning,
        create_opts: &CreateOptions,
    ) -> Result<DirectClient, KopiaError> {
        let mut args = vec!["repository".into(), "create".into()];
        args.extend(spec.backend_args());
        args.extend(cache.args());
        args.extend(create_opts.args());
        DirectClient::open(&self.runner, &args).await
    }
}
