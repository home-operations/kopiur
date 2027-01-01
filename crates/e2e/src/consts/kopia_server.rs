//! The kopia repository server fixture ([`crate::kopia_server`]).

/// Name of the server's `Deployment`, `Service` and `app` label.
///
/// Not `kopia-server`: Kubernetes gives every pod in the namespace environment
/// variables named after each Service, and `KOPIA_SERVER_*` is kopia's own prefix.
pub const KOPIA_SERVER_NAME: &str = "e2e-kopia-server";
/// Port the server listens on, and its `Service` port; kopia's default.
pub const KOPIA_SERVER_PORT: u16 = 51515;
/// The address a `backend.kopiaServer.url` points at. The certificate names this host.
pub const KOPIA_SERVER_URL: &str = "https://e2e-kopia-server.kopiur-e2e.svc.cluster.local:51515";
/// PVC holding the server's repository, its kopia config and nothing of anyone else's.
pub const PVC_KOPIA_SERVER: &str = "e2e-kopia-server-data";
/// Secret with the serving certificate and key.
pub const SECRET_KOPIA_SERVER_TLS: &str = "e2e-kopia-server-tls";
/// Certificate key inside [`SECRET_KOPIA_SERVER_TLS`].
pub const KEY_KOPIA_SERVER_CERT: &str = "tls.crt";
/// Private-key key inside [`SECRET_KOPIA_SERVER_TLS`].
pub const KEY_KOPIA_SERVER_KEY: &str = "tls.key";
/// `ConfigMap` with the CA that signed the certificate, for `trust.caBundle`.
pub const CM_KOPIA_SERVER_CA: &str = "e2e-kopia-server-ca";
/// CA key inside [`CM_KOPIA_SERVER_CA`]; the default of `trust.caBundle.key`.
pub const KEY_KOPIA_SERVER_CA: &str = "ca.crt";
/// Password of the server's repository. Deliberately not
/// [`KOPIA_PASSWORD`](super::KOPIA_PASSWORD), so a mover that opens a repository with
/// the wrong kind of password cannot pass by accident.
pub const KOPIA_SERVER_REPO_PASSWORD: &str = "e2e-server-repo-password";
/// User for `kopia server refresh`.
pub const KOPIA_SERVER_CONTROL_USER: &str = "control";
/// Password for `kopia server refresh`.
pub const KOPIA_SERVER_CONTROL_PASSWORD: &str = "e2e-server-control-password";
