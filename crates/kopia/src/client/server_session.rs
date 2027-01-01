//! Connecting to a repository through a kopia repository server.

use super::connect::Access;
use super::connected::{ReadSession, ServerRoute, WriteSession};
use super::{CacheTuning, KopiaClient};
use crate::error::KopiaError;

/// A read-write login to a repository server: snapshots, policies, pins and deletes, as
/// far as the server's access rules allow.
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::ServerClient) -> Result<(), kopiur_kopia::KopiaError> {
/// session.snapshot_pin("k1", "keep").await?;
/// session.repository_status().await?;
/// # Ok(())
/// # }
/// ```
///
/// What needs the repository's storage does not compile:
///
/// ```compile_fail,E0599
/// # async fn run(session: kopiur_kopia::ServerClient) {
/// let _ = session.maintenance_run(kopiur_kopia::MaintenanceMode::Quick).await;
/// # }
/// ```
///
/// The same call on a [`DirectClient`](super::DirectClient) compiles:
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::DirectClient) {
/// let _ = session.maintenance_run(kopiur_kopia::MaintenanceMode::Quick).await;
/// # }
/// ```
///
/// ```compile_fail,E0599
/// # async fn run(session: kopiur_kopia::ServerClient) {
/// let _ = session.repository_throttle_set(&Default::default()).await;
/// # }
/// ```
///
/// The same call on a [`DirectClient`](super::DirectClient) compiles:
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::DirectClient) {
/// let _ = session.repository_throttle_set(&Default::default()).await;
/// # }
/// ```
///
/// ```compile_fail,E0599
/// # fn run(session: kopiur_kopia::ServerClient) {
/// let _ = session.server_start(&Default::default(), None);
/// # }
/// ```
///
/// The same call on a [`DirectClient`](super::DirectClient) compiles:
///
/// ```no_run
/// # fn run(session: kopiur_kopia::DirectClient) {
/// let _ = session.server_start(&Default::default(), None);
/// # }
/// ```
///
/// Nor does going back to connecting or creating:
///
/// ```compile_fail,E0599
/// # async fn run(session: kopiur_kopia::ServerClient, spec: kopiur_kopia::ConnectSpec) {
/// let _ = session.repository_connect(&spec, Default::default()).await;
/// # }
/// ```
///
/// The same call on a [`KopiaClient`] compiles:
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::KopiaClient, spec: kopiur_kopia::ConnectSpec) {
/// let _ = session.repository_connect(&spec, Default::default()).await;
/// # }
/// ```
///
/// ```compile_fail,E0599
/// # async fn run(session: kopiur_kopia::ServerClient, spec: kopiur_kopia::ConnectSpec) {
/// let _ = session.repository_create(&spec, Default::default(), &Default::default()).await;
/// # }
/// ```
///
/// The same call on a [`KopiaClient`] compiles:
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::KopiaClient, spec: kopiur_kopia::ConnectSpec) {
/// let _ = session.repository_create(&spec, Default::default(), &Default::default()).await;
/// # }
/// ```
pub type ServerClient = WriteSession<ServerRoute>;

/// A login to a repository server that Kopiur only reads through.
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::ServerReadClient) -> Result<(), kopiur_kopia::KopiaError> {
/// session.snapshot_list_all().await?;
/// session.snapshot_restore("k1", "/target").await?;
/// # Ok(())
/// # }
/// ```
///
/// The server would carry out a write even on a `--readonly` connection, so it must not
/// compile:
///
/// ```compile_fail,E0599
/// # async fn run(session: kopiur_kopia::ServerReadClient) {
/// let _ = session.snapshot_create("/data", &Default::default(), None).await;
/// # }
/// ```
///
/// The same call on a [`ServerClient`] compiles:
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::ServerClient) {
/// let _ = session.snapshot_create("/data", &Default::default(), None).await;
/// # }
/// ```
///
/// ```compile_fail,E0599
/// # async fn run(session: kopiur_kopia::ServerReadClient) {
/// let _ = session.snapshot_delete("k1").await;
/// # }
/// ```
///
/// The same call on a [`ServerClient`] compiles:
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::ServerClient) {
/// let _ = session.snapshot_delete("k1").await;
/// # }
/// ```
///
/// ```compile_fail,E0599
/// # async fn run(session: kopiur_kopia::ServerReadClient) {
/// let _ = session.snapshot_pin("k1", "keep").await;
/// # }
/// ```
///
/// The same call on a [`ServerClient`] compiles:
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::ServerClient) {
/// let _ = session.snapshot_pin("k1", "keep").await;
/// # }
/// ```
///
/// ```compile_fail,E0599
/// # async fn run(session: kopiur_kopia::ServerReadClient) {
/// let _ = session.policy_set("u@h", &Default::default()).await;
/// # }
/// ```
///
/// The same call on a [`ServerClient`] compiles:
///
/// ```no_run
/// # async fn run(session: kopiur_kopia::ServerClient) {
/// let _ = session.policy_set("u@h", &Default::default()).await;
/// # }
/// ```
pub type ServerReadClient = ReadSession<ServerRoute>;

/// How to log in to a repository server. The user's password is not here: kopia reads it
/// from [`crate::env::PASSWORD_ENV`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConnect {
    /// The server's address. kopia accepts only `https://`.
    pub url: String,
    /// SHA-256 of the server's own certificate, as hex without colons (kopia refuses
    /// colons, and a CA's fingerprint does not work). `None` verifies the certificate
    /// and its host name against the system's CAs, or against the bundle
    /// `SSL_CERT_FILE` names in the client's environment. kopia does not store that
    /// variable, so whatever runs kopia on this connection later has to set it too.
    pub fingerprint: Option<String>,
    /// The username half of the account on the server.
    pub username: String,
    /// The hostname half of the account on the server.
    pub hostname: String,
}

/// Build the args for `kopia repository connect server`. Pure.
pub(super) fn server_connect_args(
    server: &ServerConnect,
    cache: CacheTuning,
    access: Access,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "repository".into(),
        "connect".into(),
        "server".into(),
        "--url".into(),
        server.url.clone(),
    ];
    if let Some(fingerprint) = &server.fingerprint {
        args.push("--server-cert-fingerprint".into());
        args.push(fingerprint.clone());
    }
    // Joined with `=`, because a name may start with `-`.
    args.push(format!("--override-username={}", server.username));
    args.push(format!("--override-hostname={}", server.hostname));
    args.extend(cache.args());
    match access {
        Access::ReadWrite => {}
        Access::ReadOnly => args.push("--readonly".into()),
    }
    args
}

impl KopiaClient {
    /// Log in to a repository server (`kopia repository connect server`).
    pub async fn repository_connect_server(
        &self,
        server: &ServerConnect,
        cache: CacheTuning,
    ) -> Result<ServerClient, KopiaError> {
        let args = server_connect_args(server, cache, Access::ReadWrite);
        ServerClient::open(&self.runner, &args).await
    }

    /// Log in to a repository server for reading only. `--readonly` is passed, but the
    /// server does not enforce it: the returned type does.
    pub async fn repository_connect_server_readonly(
        &self,
        server: &ServerConnect,
        cache: CacheTuning,
    ) -> Result<ServerReadClient, KopiaError> {
        let args = server_connect_args(server, cache, Access::ReadOnly);
        ServerReadClient::open(&self.runner, &args).await
    }
}
