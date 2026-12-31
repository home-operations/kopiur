//! The kopia connection behind `--local`: to the storage itself, or to a kopia
//! server.

use std::collections::BTreeMap;
use std::path::Path;

use kopiur_api::backend::ServerUrl;
use kopiur_api::repository::{RepositoryRoute, ServerAccess};
use kopiur_kopia::{
    CacheTuning, DirectReadClient, KopiaClient, KopiaClientBuilder, KopiaError, KopiaErrorClass,
    ServerReadClient, SessionCmd,
};
use kopiur_mover::env::SSL_CERT_FILE;
use kopiur_mover::repo_meta::{ConnectError, direct_to_repository_connect};
use kopiur_mover::workspec::{ServerConnectSpec, ServerTrustSpec};
use kopiur_ops::error::UnopenableRepository;

use super::super::resolve::BrowseTarget;
use crate::error::CliError;

/// An open connection, for reading only.
pub(super) enum Connection {
    /// kopia opened the storage.
    Direct(DirectReadClient),
    /// kopia logged in to a server.
    Server(ServerReadClient),
}

impl Connection {
    /// Connect to `target`'s repository with the kopia at `bin`. `env` holds the
    /// credentials; `workdir` is private, and everything kopia writes goes there.
    pub(super) async fn open(
        bin: &Path,
        target: &BrowseTarget,
        env: &BTreeMap<String, String>,
        workdir: &Path,
    ) -> Result<Self, CliError> {
        let builder = client_builder(bin, env, workdir);
        match &target.repo.route {
            RepositoryRoute::Direct(direct) => {
                // The resolved `tls.caBundleRef` PEM rides the connect spec as a kopia
                // flag (`--root-ca-pem-base64`), so a private-CA S3 endpoint verifies
                // on this machine too — no OS trust-store edits, any platform.
                let mut connect =
                    direct_to_repository_connect(direct.backend(), target.ca_bundle_pem.clone())
                        .to_connect_spec();
                // SFTP/GCS/rclone file credentials: the exact mover materialization,
                // fed from the Secret map instead of the process env.
                kopiur_mover::credentials::materialize_with(
                    &mut connect,
                    &workdir.join("creds"),
                    &|key| env.get(key).cloned(),
                )
                .map_err(|e| CliError::LocalIo {
                    what: format!("staging file-based credentials under {}", workdir.display()),
                    source: std::io::Error::other(e.to_string()),
                })?;
                let client = builder.build();
                client
                    .repository_connect_readonly(&connect, CacheTuning::default())
                    .await
                    .map(Connection::Direct)
                    .map_err(|source| CliError::LocalKopia {
                        what: format!("read-only connect to repository {}", target.repo.name),
                        source: Box::new(source),
                    })
            }
            RepositoryRoute::Server(server) => {
                let spec =
                    ServerConnectSpec::new(server, target.repo.mode, target.ca_bundle_pem.clone())
                        .map_err(ConnectError::from)
                        .map_err(UnopenableRepository::from)
                        .map_err(kopiur_ops::OpsError::from)?;
                let client = trust_server(builder, &spec, workdir)?.build();
                client
                    .repository_connect_server_readonly(&spec.to_kopia(), CacheTuning::default())
                    .await
                    .map(Connection::Server)
                    .map_err(|source| CliError::LocalServer {
                        repository: target.repo.name.clone(),
                        url: server.url().to_string(),
                        advice: advice(server, source.class(), cfg!(target_os = "macos")),
                        source: Box::new(source),
                    })
            }
        }
    }

    /// Run one of the closed set of reading commands, streaming its stdout to `sink`.
    pub(super) async fn stream(
        &self,
        cmd: &SessionCmd,
        sink: &mut (dyn tokio::io::AsyncWrite + Unpin + Send),
    ) -> Result<u64, KopiaError> {
        match self {
            Connection::Direct(kopia) => kopia.stream_session_cmd(cmd, sink).await,
            Connection::Server(kopia) => kopia.stream_session_cmd(cmd, sink).await,
        }
    }
}

/// kopia with its files under `workdir` and `env` in its environment.
fn client_builder(
    bin: &Path,
    env: &BTreeMap<String, String>,
    workdir: &Path,
) -> KopiaClientBuilder {
    let path = |name: &str| workdir.join(name).display().to_string();
    let builder = KopiaClient::builder()
        .binary(bin)
        .env(
            kopiur_kopia::env::CONFIG_PATH_ENV,
            path("repository.config"),
        )
        .env(kopiur_kopia::env::CACHE_DIRECTORY_ENV, path("cache"))
        .env(kopiur_kopia::env::LOG_DIR_ENV, path("logs"));
    env.iter().fold(builder, |b, (k, v)| b.env(k, v))
}

/// Give kopia the CA bundle the server is verified with, if there is one. kopia
/// reads it from the file `SSL_CERT_FILE` names on every command and never stores
/// it, so it belongs to the client's environment, not to the connect.
fn trust_server(
    builder: KopiaClientBuilder,
    spec: &ServerConnectSpec,
    workdir: &Path,
) -> Result<KopiaClientBuilder, CliError> {
    let pem = match &spec.trust {
        // `file` is a path in a mover pod.
        ServerTrustSpec::CaBundle { file: _, pem } => pem,
        ServerTrustSpec::Fingerprint(_) | ServerTrustSpec::SystemRoots => return Ok(builder),
    };
    let file = workdir.join("server-ca.pem");
    std::fs::write(&file, pem).map_err(|source| CliError::LocalIo {
        what: format!("writing the server's CA bundle to {}", file.display()),
        source,
    })?;
    Ok(builder.env(SSL_CERT_FILE, file.display().to_string()))
}

/// **Pure.** What to say after kopia's own error, given what is known about the
/// server.
pub(super) fn advice(server: &ServerAccess, class: KopiaErrorClass, macos: bool) -> String {
    let ca_bundle = matches!(
        server.trust(),
        kopiur_api::backend::TrustAnchor::CaBundle { .. }
    );
    match class {
        KopiaErrorClass::RepositoryUnavailable => match cluster_name(server.url()) {
            Some(host) => format!(
                "{host:?} looks like a name that only exists inside the cluster, so this machine \
                 cannot reach it. Fix: drop --local to read through a session pod in the cluster"
            ),
            None => "Fix: check the server is running and reachable from this machine, or drop \
                     --local to read through a session pod in the cluster"
                .to_string(),
        },
        KopiaErrorClass::ServerCertificateUntrusted if ca_bundle && macos => {
            "kopia on macOS only trusts the keychain and ignores trust.caBundle. Fix: add the CA \
             to the keychain, or drop --local"
                .to_string()
        }
        KopiaErrorClass::ServerCertificateUntrusted => {
            "Fix: correct spec.backend.kopiaServer.trust. If only this machine is affected, \
             something between it and the server answers with another certificate: drop --local"
                .to_string()
        }
        KopiaErrorClass::AuthFailure
        | KopiaErrorClass::AccessDenied
        | KopiaErrorClass::ServerAccessDenied => format!(
            "Fix: check that the server has a user {:?} and that the Secret in \
             spec.backend.kopiaServer.login.passwordSecretRef holds its password",
            server.login().to_string()
        ),
        KopiaErrorClass::PermissionDenied
        | KopiaErrorClass::NotFound
        | KopiaErrorClass::Locked
        | KopiaErrorClass::SourceError
        | KopiaErrorClass::UnsupportedOnServer
        | KopiaErrorClass::Unknown => {
            "Fix: check that the local kopia is no older than the server's, or drop --local"
                .to_string()
        }
    }
}

/// The host of `url` when it is, by its form, a Kubernetes Service name: `kopia`,
/// `kopia.backups.svc` or anything under `cluster.local`. `kopia.backups` cannot be
/// told from a domain.
fn cluster_name(url: &ServerUrl) -> Option<&str> {
    let authority = url.as_str().strip_prefix("https://")?;
    let host = authority.rsplit_once(':')?.0;
    let labels: Vec<&str> = host.trim_end_matches('.').split('.').collect();
    let is_service = match labels.as_slice() {
        // An IPv6 address has no dots either.
        [single] => *single != "localhost" && !single.starts_with('['),
        [.., "svc"] | [.., "cluster", "local"] => true,
        [..] => false,
    };
    is_service.then_some(host)
}

#[cfg(test)]
mod tests;
